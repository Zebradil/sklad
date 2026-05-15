use std::fmt;

use crate::scope::Scope;

#[derive(Debug)]
pub enum AuthError {
    Missing,
    Malformed,
    Unknown,
    Revoked,
    InsufficientScope { required: Scope, granted: String },
    Internal(String),
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AuthError::Missing => write!(f, "missing authorization header"),
            AuthError::Malformed => write!(f, "malformed authorization header"),
            AuthError::Unknown => write!(f, "unknown token"),
            AuthError::Revoked => write!(f, "token has been revoked"),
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
