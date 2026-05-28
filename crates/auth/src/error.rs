use std::fmt;

use crate::scope::Scope;

#[derive(Debug)]
pub enum AuthError {
    Missing,
    Malformed,
    Unknown,
    Revoked,
    Expired,
    InvalidIssuer,
    InvalidAudience,
    /// Signature did not verify against the JWK identified by `kid`. Kept
    /// distinct from [`AuthError::Malformed`] so metrics/logs separate
    /// attack-shaped failures from structurally bad tokens.
    InvalidSignature,
    InsufficientScope {
        required: Scope,
        granted: String,
    },
    Internal(String),
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AuthError::Missing => write!(f, "missing authorization header"),
            AuthError::Malformed => write!(f, "malformed authorization header"),
            AuthError::Unknown => write!(f, "unknown token"),
            AuthError::Revoked => write!(f, "token has been revoked"),
            AuthError::Expired => write!(f, "token expired"),
            AuthError::InvalidIssuer => write!(f, "token issuer not accepted"),
            AuthError::InvalidAudience => write!(f, "token audience not accepted"),
            AuthError::InvalidSignature => write!(f, "token signature invalid"),
            AuthError::InsufficientScope { required, granted } => write!(
                f,
                "insufficient scope: required {required}, granted [{granted}]"
            ),
            AuthError::Internal(msg) => write!(f, "internal auth error: {msg}"),
        }
    }
}

impl std::error::Error for AuthError {}

impl AuthError {
    pub fn error_code(&self) -> &'static str {
        match self {
            AuthError::Missing => "missing_token",
            AuthError::Malformed => "malformed_token",
            AuthError::Unknown => "unknown_token",
            AuthError::Revoked => "revoked_token",
            AuthError::Expired => "expired_token",
            AuthError::InvalidIssuer => "invalid_issuer",
            AuthError::InvalidAudience => "invalid_audience",
            AuthError::InvalidSignature => "invalid_signature",
            AuthError::InsufficientScope { .. } => "insufficient_scope",
            AuthError::Internal(_) => "internal_error",
        }
    }

    pub fn status_code(&self) -> u16 {
        match self {
            AuthError::InsufficientScope { .. } => 403,
            AuthError::Internal(_) => 500,
            _ => 401,
        }
    }
}
