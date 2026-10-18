//! Share-link registry: one row per minted link to one KB page.
//!
//! Sibling to [`crate::store::TokenStore`] over the same SQLite file, so the
//! existing backup procedure covers it and it stays out of the index database
//! (which is disposable and rebuilt from the git tree on boot).
//!
//! Unlike a bearer token the id is stored **in plaintext**: a link grants read
//! access to one page the owner deliberately shared, so the blast radius of a
//! database leak equals the blast radius of the pages already shared — and
//! plaintext is what lets `share list` show the owner the live URLs.

use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sqlx::SqlitePool;

use crate::error::AuthError;
use crate::store::{open_pool, unix_now};

/// Random bytes behind a link id. 128 bits is far past guessing range for an
/// endpoint that answers 404 to everything it does not recognize.
const ID_BYTES: usize = 16;
/// base64url-no-pad encoding of [`ID_BYTES`] bytes: ceil(16 * 4 / 3) chars.
const ID_LEN: usize = 22;

#[derive(Debug, Clone)]
pub struct ShareRecord {
    pub id: String,
    /// Vault-relative path of the shared page, including the `.md` suffix.
    pub path: String,
    pub label: Option<String>,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    pub revoked_at: Option<i64>,
}

impl ShareRecord {
    /// Public URL of this link under `base` (e.g. `https://kb.example.com`).
    pub fn url(&self, base: &str) -> String {
        format!("{}/s/{}", base.trim_end_matches('/'), self.id)
    }
}

#[derive(Clone)]
pub struct ShareStore {
    pool: SqlitePool,
}

impl ShareStore {
    pub async fn open(path: &Path) -> Result<Self, AuthError> {
        Ok(Self {
            pool: open_pool(path).await?,
        })
    }

    pub async fn migrate(&self) -> Result<(), AuthError> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS shares (
                id TEXT PRIMARY KEY,
                path TEXT NOT NULL,
                label TEXT,
                created_at INTEGER NOT NULL,
                last_used_at INTEGER,
                revoked_at INTEGER
            )",
        )
        .execute(&self.pool)
        .await
        .map_err(|e| AuthError::Internal(format!("running share migration: {e}")))?;

        Ok(())
    }

    /// Mint a link for `path`. Minting the same path twice deliberately
    /// creates two independent rows: links are per-recipient, not per-page.
    pub async fn issue(&self, path: &str, label: Option<&str>) -> Result<ShareRecord, AuthError> {
        let id = generate_id();
        let now = unix_now()?;

        sqlx::query("INSERT INTO shares (id, path, label, created_at) VALUES (?, ?, ?, ?)")
            .bind(&id)
            .bind(path)
            .bind(label)
            .bind(now)
            .execute(&self.pool)
            .await
            .map_err(|e| AuthError::Internal(format!("inserting share: {e}")))?;

        Ok(ShareRecord {
            id,
            path: path.to_owned(),
            label: label.map(str::to_owned),
            created_at: now,
            last_used_at: None,
            revoked_at: None,
        })
    }

    /// The newest live link for `path` whose label matches `label`, ignoring
    /// case. Lets the web view hand back the link already sent to a
    /// recipient instead of minting a second one.
    pub async fn find_live(
        &self,
        path: &str,
        label: &str,
    ) -> Result<Option<ShareRecord>, AuthError> {
        let row = sqlx::query_as::<_, (String, Option<String>, i64, Option<i64>)>(
            "SELECT id, label, created_at, last_used_at FROM shares \
             WHERE path = ? AND label = ? COLLATE NOCASE AND revoked_at IS NULL \
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(path)
        .bind(label)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| AuthError::Internal(format!("querying share: {e}")))?;

        Ok(
            row.map(|(id, label, created_at, last_used_at)| ShareRecord {
                id,
                path: path.to_owned(),
                label,
                created_at,
                last_used_at,
                revoked_at: None,
            }),
        )
    }

    /// One row by id, revoked or not, without recording a view.
    pub async fn get(&self, id: &str) -> Result<Option<ShareRecord>, AuthError> {
        let row = sqlx::query_as::<_, (String, Option<String>, i64, Option<i64>, Option<i64>)>(
            "SELECT path, label, created_at, last_used_at, revoked_at FROM shares WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| AuthError::Internal(format!("querying share: {e}")))?;

        Ok(row.map(
            |(path, label, created_at, last_used_at, revoked_at)| ShareRecord {
                id: id.to_owned(),
                path,
                label,
                created_at,
                last_used_at,
                revoked_at,
            },
        ))
    }

    /// Look up a live link and record the view. The distinct error variants
    /// exist for metrics and logs only — every caller-visible failure on
    /// `/s/<id>` is the same 404.
    pub async fn verify(&self, id: &str) -> Result<ShareRecord, AuthError> {
        if !is_well_formed(id) {
            return Err(AuthError::Malformed);
        }

        let row = sqlx::query_as::<_, (String, Option<String>, i64, Option<i64>, Option<i64>)>(
            "SELECT path, label, created_at, last_used_at, revoked_at FROM shares WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| AuthError::Internal(format!("querying share: {e}")))?;

        let (path, label, created_at, last_used_at, revoked_at) = row.ok_or(AuthError::Unknown)?;

        if revoked_at.is_some() {
            return Err(AuthError::Revoked);
        }

        let now = unix_now()?;
        if let Err(e) = sqlx::query("UPDATE shares SET last_used_at = ? WHERE id = ?")
            .bind(now)
            .bind(id)
            .execute(&self.pool)
            .await
        {
            tracing::warn!(share_id = %id, error = %e, "failed to update share last_used_at");
        }

        Ok(ShareRecord {
            id: id.to_owned(),
            path,
            label,
            created_at,
            last_used_at,
            revoked_at,
        })
    }

    /// All rows, newest first. Pass `live_only` to hide revoked links; the
    /// revoked rows are never deleted so the record of what was shared with
    /// whom survives.
    pub async fn list(&self, live_only: bool) -> Result<Vec<ShareRecord>, AuthError> {
        let sql = if live_only {
            "SELECT id, path, label, created_at, last_used_at, revoked_at FROM shares \
             WHERE revoked_at IS NULL ORDER BY created_at DESC"
        } else {
            "SELECT id, path, label, created_at, last_used_at, revoked_at FROM shares \
             ORDER BY created_at DESC"
        };
        let rows = sqlx::query_as::<
            _,
            (
                String,
                String,
                Option<String>,
                i64,
                Option<i64>,
                Option<i64>,
            ),
        >(sql)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| AuthError::Internal(format!("listing shares: {e}")))?;

        Ok(rows
            .into_iter()
            .map(
                |(id, path, label, created_at, last_used_at, revoked_at)| ShareRecord {
                    id,
                    path,
                    label,
                    created_at,
                    last_used_at,
                    revoked_at,
                },
            )
            .collect())
    }

    /// Revoke a link. Returns `false` when the id is unknown or already
    /// revoked — revoking twice is not an error.
    pub async fn revoke(&self, id: &str) -> Result<bool, AuthError> {
        let now = unix_now()?;
        let result =
            sqlx::query("UPDATE shares SET revoked_at = ? WHERE id = ? AND revoked_at IS NULL")
                .bind(now)
                .bind(id)
                .execute(&self.pool)
                .await
                .map_err(|e| AuthError::Internal(format!("revoking share: {e}")))?;

        Ok(result.rows_affected() > 0)
    }
}

fn generate_id() -> String {
    let bytes: [u8; ID_BYTES] = rand::random();
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Cheap shape check so an obviously bogus id never reaches the database.
fn is_well_formed(id: &str) -> bool {
    id.len() == ID_LEN
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn temp_store() -> ShareStore {
        let store = ShareStore::open(Path::new(":memory:")).await.unwrap();
        store.migrate().await.unwrap();
        store
    }

    #[tokio::test]
    async fn migrate_is_idempotent() {
        let store = temp_store().await;
        store.migrate().await.unwrap();
        assert!(store.list(false).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn issue_then_verify() {
        let store = temp_store().await;
        let minted = store
            .issue("reference/books/rust-book.md", Some("for jane"))
            .await
            .unwrap();
        assert_eq!(minted.id.len(), ID_LEN);

        let found = store.verify(&minted.id).await.unwrap();
        assert_eq!(found.path, "reference/books/rust-book.md");
        assert_eq!(found.label.as_deref(), Some("for jane"));
    }

    #[tokio::test]
    async fn verify_records_last_used() {
        let store = temp_store().await;
        let minted = store.issue("areas/health.md", None).await.unwrap();
        assert!(minted.last_used_at.is_none());

        store.verify(&minted.id).await.unwrap();

        let row = store
            .list(true)
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.id == minted.id)
            .unwrap();
        assert!(row.last_used_at.is_some());
    }

    #[tokio::test]
    async fn verify_rejects_unknown_and_malformed() {
        let store = temp_store().await;
        assert!(matches!(
            store.verify("aaaaaaaaaaaaaaaaaaaaaa").await,
            Err(AuthError::Unknown)
        ));
        assert!(matches!(
            store.verify("too-short").await,
            Err(AuthError::Malformed)
        ));
        assert!(matches!(
            store.verify("../../../../etc/passwd..").await,
            Err(AuthError::Malformed)
        ));
    }

    #[tokio::test]
    async fn revoke_is_idempotent_and_blocks_verify() {
        let store = temp_store().await;
        let minted = store.issue("areas/health.md", None).await.unwrap();

        assert!(store.revoke(&minted.id).await.unwrap());
        assert!(!store.revoke(&minted.id).await.unwrap());

        assert!(matches!(
            store.verify(&minted.id).await,
            Err(AuthError::Revoked)
        ));
        // The row survives revocation; only the live listing hides it.
        assert!(store.list(true).await.unwrap().is_empty());
        assert_eq!(store.list(false).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn two_mints_of_one_path_are_independent() {
        let store = temp_store().await;
        let a = store.issue("areas/health.md", Some("alice")).await.unwrap();
        let b = store.issue("areas/health.md", Some("bob")).await.unwrap();
        assert_ne!(a.id, b.id);

        store.revoke(&a.id).await.unwrap();
        assert!(matches!(store.verify(&a.id).await, Err(AuthError::Revoked)));
        assert_eq!(store.verify(&b.id).await.unwrap().path, "areas/health.md");
    }

    #[tokio::test]
    async fn find_live_matches_path_and_label_ignoring_case() {
        let store = temp_store().await;
        let jane = store.issue("areas/health.md", Some("Jane")).await.unwrap();
        store.issue("areas/health.md", Some("Bob")).await.unwrap();
        store
            .issue("people/jane-doe.md", Some("Jane"))
            .await
            .unwrap();

        let found = store.find_live("areas/health.md", "jane").await.unwrap();
        assert_eq!(found.unwrap().id, jane.id);
        assert!(
            store
                .find_live("areas/health.md", "Alice")
                .await
                .unwrap()
                .is_none()
        );

        store.revoke(&jane.id).await.unwrap();
        assert!(
            store
                .find_live("areas/health.md", "Jane")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn get_returns_revoked_rows_without_recording_a_view() {
        let store = temp_store().await;
        let minted = store.issue("areas/health.md", None).await.unwrap();
        store.revoke(&minted.id).await.unwrap();

        let row = store.get(&minted.id).await.unwrap().unwrap();
        assert_eq!(row.path, "areas/health.md");
        assert!(row.revoked_at.is_some());
        assert!(row.last_used_at.is_none());
        assert!(store.get("aaaaaaaaaaaaaaaaaaaaaa").await.unwrap().is_none());
    }

    #[test]
    fn url_joins_base_without_double_slash() {
        let rec = ShareRecord {
            id: "abc".to_owned(),
            path: "areas/health.md".to_owned(),
            label: None,
            created_at: 0,
            last_used_at: None,
            revoked_at: None,
        };
        assert_eq!(
            rec.url("https://kb.example.com"),
            "https://kb.example.com/s/abc"
        );
        assert_eq!(
            rec.url("https://kb.example.com/"),
            "https://kb.example.com/s/abc"
        );
    }
}
