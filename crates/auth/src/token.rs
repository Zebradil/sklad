use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::Rng;

use crate::scope::Scopes;

/// Marker prefix on every bearer token plaintext. Exposed so the HTTP
/// auth layer can dispatch `kbsk_…` strings to the bearer store and
/// route everything else to the OAuth JWKS verifier without duplicating
/// the literal.
pub const TOKEN_PREFIX: &str = "kbsk_";
const ID_LEN: usize = 8;
const SECRET_BYTES: usize = 32;
// base64url-no-pad encoding of 32 bytes produces ceil(32*4/3) = 43 characters
const SECRET_B64_LEN: usize = 43;

#[derive(Debug, Clone)]
pub struct TokenIdentity {
    pub token_id: String,
    pub token_name: String,
    pub scopes: Scopes,
}

#[derive(Debug)]
pub struct IssuedToken {
    pub id: String,
    pub plaintext: String,
    pub hash: String,
    pub name: String,
    pub scopes: Scopes,
}

pub fn generate_token(name: &str, scopes: Scopes) -> Result<IssuedToken, crate::AuthError> {
    let id = generate_id();
    let secret_bytes: [u8; SECRET_BYTES] = rand::thread_rng().r#gen();
    let secret = URL_SAFE_NO_PAD.encode(secret_bytes);
    let plaintext = format!("{TOKEN_PREFIX}{id}_{secret}");
    let hash = hash_secret(&secret)?;

    Ok(IssuedToken {
        id,
        plaintext,
        hash,
        name: name.to_owned(),
        scopes,
    })
}

pub fn parse_token(plaintext: &str) -> Option<(&str, &str)> {
    let rest = plaintext.strip_prefix(TOKEN_PREFIX)?;
    let id = rest.get(..ID_LEN)?;
    let remainder = rest.get(ID_LEN..)?;
    let secret = remainder.strip_prefix('_')?;
    if secret.len() != SECRET_B64_LEN {
        return None;
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    {
        return None;
    }
    if !secret
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    Some((id, secret))
}

pub fn verify_hash(secret: &str, hash: &str) -> bool {
    use argon2::Argon2;
    use argon2::password_hash::PasswordHash;
    use argon2::password_hash::PasswordVerifier;

    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(secret.as_bytes(), &parsed)
        .is_ok()
}

fn hash_secret(secret: &str) -> Result<String, crate::AuthError> {
    use argon2::Argon2;
    use argon2::password_hash::PasswordHasher;
    use argon2::password_hash::SaltString;
    use argon2::password_hash::rand_core::OsRng;

    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(secret.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| crate::AuthError::Internal(format!("hashing failed: {e}")))
}

fn generate_id() -> String {
    use rand::Rng;
    use rand::distributions::Alphanumeric;

    rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(ID_LEN)
        .map(char::from)
        .collect::<String>()
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope::Scope;

    #[test]
    fn generate_and_parse_roundtrip() {
        let scopes = Scopes::new(vec![Scope::KbRead]);
        let issued = generate_token("test", scopes).expect("token generation should succeed");

        assert!(issued.plaintext.starts_with("kbsk_"));
        let (id, secret) = parse_token(&issued.plaintext).expect("should parse");
        assert_eq!(id, issued.id);
        assert!(verify_hash(secret, &issued.hash));
    }

    #[test]
    fn parse_rejects_garbage() {
        assert!(parse_token("not_a_token").is_none());
        assert!(parse_token("kbsk_short").is_none());
        assert!(parse_token("kbsk_12345678_").is_none());
        assert!(parse_token("").is_none());
    }

    #[test]
    fn wrong_secret_fails_verification() {
        let scopes = Scopes::new(vec![Scope::KbRead]);
        let issued = generate_token("test", scopes).expect("token generation should succeed");
        assert!(!verify_hash("wrong_secret", &issued.hash));
    }
}
