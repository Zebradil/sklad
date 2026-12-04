use std::sync::Arc;

use sklad_auth::TokenIdentity;
use sklad_storage::fs::Root;
use sklad_storage::kb::Kb;
use sklad_storage::write::WritePipeline;

/// Default kind names behind `inbox_capture` and `journal_append`. The
/// definition has no property that marks a kind as the inbox or the
/// journal, so the server config names them.
pub const DEFAULT_INBOX_KIND: &str = "inbox";
pub const DEFAULT_JOURNAL_KIND: &str = "journal";

/// Everything a write tool needs at call-time: the pipeline, the KB snapshot
/// (definition, templates and index) for pre/post lookups, the read-only KB
/// root for direct reads, the configured journal timezone, and the kinds the
/// two shortcut tools write.
#[derive(Clone)]
pub struct WriteCtx {
    pub pipeline: WritePipeline,
    pub kb: Arc<Kb>,
    pub root: Arc<Root>,
    pub journal_tz: String,
    pub inbox_kind: String,
    pub journal_kind: String,
}

impl WriteCtx {
    pub fn new(pipeline: WritePipeline, kb: Arc<Kb>, root: Arc<Root>, journal_tz: String) -> Self {
        Self {
            pipeline,
            kb,
            root,
            journal_tz,
            inbox_kind: DEFAULT_INBOX_KIND.to_owned(),
            journal_kind: DEFAULT_JOURNAL_KIND.to_owned(),
        }
    }

    #[must_use]
    pub fn with_kinds(mut self, inbox: String, journal: String) -> Self {
        self.inbox_kind = inbox;
        self.journal_kind = journal;
        self
    }
}

/// Read the live identity passed via the request extensions, falling back to
/// a placeholder when missing (which only happens in test or admin contexts;
/// the surrounding scope check in `SkladHandler::call_tool` rejects unauth
/// callers before dispatch).
pub fn identity_or_anonymous(identity: Option<TokenIdentity>) -> TokenIdentity {
    use sklad_auth::scope::Scopes;
    identity.unwrap_or_else(|| TokenIdentity {
        token_id: "anonymous".to_owned(),
        token_name: "anonymous".to_owned(),
        scopes: Scopes::new(vec![]),
    })
}
