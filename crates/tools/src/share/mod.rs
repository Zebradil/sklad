//! Share-link tools: mint, list, and revoke links to a single KB page.
//!
//! Minting is a deliberate act that writes one registry row — it does not go
//! through the write pipeline, does not touch the working tree, and produces
//! no commit, so sharing a note adds no noise to git history.
//!
//! All three tools require `kb:write`. No new scope is introduced: adding one
//! would mean reconfiguring the external identity provider and re-pairing
//! clients. See the issue's notes — the choice is worth revisiting if more
//! tokens are ever issued.

pub mod create;
pub mod list;
pub mod revoke;

use rmcp::ErrorData;
use rmcp::model::ErrorCode;
use serde::Serialize;
use sklad_auth::ShareStore;

/// Registry plus the public origin that link URLs are built from. The server
/// cannot infer its own external hostname, so the origin is configuration.
#[derive(Clone)]
pub struct ShareCtx {
    pub store: ShareStore,
    pub public_base_url: String,
}

/// Wire shape of one registry row.
#[derive(Debug, Serialize)]
pub struct ShareView {
    pub id: String,
    /// Vault-relative path of the shared page.
    pub path: String,
    /// Full URL to send to the recipient.
    pub url: String,
    pub label: Option<String>,
    pub created_at: String,
    /// When the link was last opened; `null` if it never was.
    pub last_used_at: Option<String>,
    pub revoked_at: Option<String>,
}

impl ShareView {
    pub fn new(record: &sklad_auth::ShareRecord, base_url: &str) -> Self {
        Self {
            id: record.id.clone(),
            path: record.path.clone(),
            url: record.url(base_url),
            label: record.label.clone(),
            created_at: crate::views::mtime_to_iso(record.created_at),
            last_used_at: record.last_used_at.map(crate::views::mtime_to_iso),
            revoked_at: record.revoked_at.map(crate::views::mtime_to_iso),
        }
    }
}

pub(crate) fn not_configured() -> ErrorData {
    ErrorData::new(
        ErrorCode::INTERNAL_ERROR,
        "share links are not configured on this server instance \
         (set web.enabled and web.public_base_url)"
            .to_owned(),
        None::<serde_json::Value>,
    )
}
