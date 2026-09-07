use std::path::Path;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

use crate::error::AuthError;
use crate::scope::Scopes;
use crate::token::{IssuedToken, TokenIdentity, generate_token, parse_token, verify_hash};

#[derive(Clone)]
pub struct TokenStore {
    pool: SqlitePool,
}

#[derive(Debug)]
pub struct TokenRecord {
    pub id: String,
    pub name: String,
    pub scopes: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    pub revoked_at: Option<i64>,
}

/// Open (creating if needed) the SQLite pool backing the auth database.
/// Shared by [`TokenStore`] and [`crate::share::ShareStore`] — both live in
/// the same file, so backup and "lose it and access ends" semantics cover
/// tokens and share links alike.
pub(crate) async fn open_pool(path: &Path) -> Result<SqlitePool, AuthError> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| AuthError::Internal(format!("creating auth db directory: {e}")))?;
    }

    let options = if path == Path::new(":memory:") {
        SqliteConnectOptions::from_str("sqlite::memory:?cache=shared")
            .map_err(|e| AuthError::Internal(format!("parsing in-memory db options: {e}")))?
    } else {
        SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
    };
    SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await
        .map_err(|e| AuthError::Internal(format!("opening auth db: {e}")))
}

impl TokenStore {
    pub async fn open(path: &Path) -> Result<Self, AuthError> {
        Ok(Self {
            pool: open_pool(path).await?,
        })
    }

    pub async fn migrate(&self) -> Result<(), AuthError> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS tokens (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                hash TEXT NOT NULL,
                scopes TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                last_used_at INTEGER,
                revoked_at INTEGER
            )",
        )
        .execute(&self.pool)
        .await
        .map_err(|e| AuthError::Internal(format!("running migration: {e}")))?;

        Ok(())
    }

    pub async fn issue(&self, name: &str, scopes: Scopes) -> Result<IssuedToken, AuthError> {
        for _ in 0..5 {
            let issued = generate_token(name, scopes.clone())?;
            let now = unix_now()?;
            let scopes_str = issued.scopes.to_space_separated();

            match sqlx::query(
                "INSERT INTO tokens (id, name, hash, scopes, created_at) VALUES (?, ?, ?, ?, ?)",
            )
            .bind(&issued.id)
            .bind(&issued.name)
            .bind(&issued.hash)
            .bind(&scopes_str)
            .bind(now)
            .execute(&self.pool)
            .await
            {
                Ok(_) => return Ok(issued),
                Err(sqlx::Error::Database(e)) if e.is_unique_violation() => continue,
                Err(e) => return Err(AuthError::Internal(format!("inserting token: {e}"))),
            }
        }
        Err(AuthError::Internal(
            "failed to generate unique token ID after 5 attempts".into(),
        ))
    }

    pub async fn verify(&self, plaintext: &str) -> Result<TokenIdentity, AuthError> {
        let (id, secret) = parse_token(plaintext).ok_or(AuthError::Malformed)?;

        let row = sqlx::query_as::<_, (String, String, String, Option<i64>)>(
            "SELECT name, hash, scopes, revoked_at FROM tokens WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| AuthError::Internal(format!("querying token: {e}")))?;

        let (name, hash, scopes_str, revoked_at) = row.ok_or(AuthError::Unknown)?;

        if revoked_at.is_some() {
            return Err(AuthError::Revoked);
        }

        if !verify_hash(secret, &hash) {
            return Err(AuthError::Unknown);
        }

        let scopes = Scopes::from_space_separated(&scopes_str).map_err(AuthError::Internal)?;

        let now = unix_now()?;
        if let Err(e) = sqlx::query("UPDATE tokens SET last_used_at = ? WHERE id = ?")
            .bind(now)
            .bind(id)
            .execute(&self.pool)
            .await
        {
            tracing::warn!(token_id = %id, error = %e, "failed to update last_used_at");
        }

        Ok(TokenIdentity {
            token_id: id.to_owned(),
            token_name: name,
            scopes,
        })
    }

    pub async fn list(&self) -> Result<Vec<TokenRecord>, AuthError> {
        let rows = sqlx::query_as::<_, (String, String, String, i64, Option<i64>, Option<i64>)>(
            "SELECT id, name, scopes, created_at, last_used_at, revoked_at FROM tokens ORDER BY created_at DESC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| AuthError::Internal(format!("listing tokens: {e}")))?;

        Ok(rows
            .into_iter()
            .map(
                |(id, name, scopes, created_at, last_used_at, revoked_at)| TokenRecord {
                    id,
                    name,
                    scopes,
                    created_at,
                    last_used_at,
                    revoked_at,
                },
            )
            .collect())
    }

    pub async fn revoke(&self, id: &str) -> Result<bool, AuthError> {
        let now = unix_now()?;
        let result =
            sqlx::query("UPDATE tokens SET revoked_at = ? WHERE id = ? AND revoked_at IS NULL")
                .bind(now)
                .bind(id)
                .execute(&self.pool)
                .await
                .map_err(|e| AuthError::Internal(format!("revoking token: {e}")))?;

        Ok(result.rows_affected() > 0)
    }
}

pub(crate) fn unix_now() -> Result<i64, AuthError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .map_err(|_| AuthError::Internal("system clock is before Unix epoch".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope::Scope;

    async fn temp_store() -> TokenStore {
        let store = TokenStore::open(Path::new(":memory:")).await.unwrap();
        // Use SQLite's `:memory:` database name for an in-memory test store.
        store.migrate().await.unwrap();
        store
    }

    #[tokio::test]
    async fn issue_and_verify() {
        let store = temp_store().await;
        let issued = store
            .issue("test-token", Scopes::new(vec![Scope::KbRead]))
            .await
            .unwrap();

        let identity = store.verify(&issued.plaintext).await.unwrap();
        assert_eq!(identity.token_id, issued.id);
        assert_eq!(identity.token_name, "test-token");
        assert!(identity.scopes.contains(Scope::KbRead));
    }

    #[tokio::test]
    async fn verify_unknown_token() {
        let store = temp_store().await;
        let err = store
            .verify("kbsk_abcdefgh_abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG")
            .await;
        assert!(matches!(err, Err(AuthError::Unknown)));
    }

    #[tokio::test]
    async fn revoke_then_verify() {
        let store = temp_store().await;
        let issued = store
            .issue("test", Scopes::new(vec![Scope::KbRead]))
            .await
            .unwrap();

        assert!(store.revoke(&issued.id).await.unwrap());

        let err = store.verify(&issued.plaintext).await;
        assert!(matches!(err, Err(AuthError::Revoked)));
    }

    #[tokio::test]
    async fn list_tokens() {
        let store = temp_store().await;
        store
            .issue("a", Scopes::new(vec![Scope::KbRead]))
            .await
            .unwrap();
        store
            .issue("b", Scopes::new(vec![Scope::KbWrite]))
            .await
            .unwrap();

        let list = store.list().await.unwrap();
        assert_eq!(list.len(), 2);
    }
}
