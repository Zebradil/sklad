use std::sync::Arc;

use kbmcp_auth::TokenIdentity;
use kbmcp_domain::templates::Templates;
use kbmcp_storage::fs::Root;
use kbmcp_storage::index::Index;
use kbmcp_storage::write::WritePipeline;

/// Everything a write tool needs at call-time: the pipeline, the index for
/// pre/post lookups, the read-only KB root for direct reads, the templates
/// cache, and the configured journal timezone.
#[derive(Clone)]
pub struct WriteCtx {
    pub pipeline: WritePipeline,
    pub index: Arc<Index>,
    pub root: Arc<Root>,
    pub templates: Arc<Templates>,
    pub journal_tz: String,
}

impl WriteCtx {
    pub fn new(
        pipeline: WritePipeline,
        index: Arc<Index>,
        root: Arc<Root>,
        templates: Arc<Templates>,
        journal_tz: String,
    ) -> Self {
        Self {
            pipeline,
            index,
            root,
            templates,
            journal_tz,
        }
    }
}

/// Stub identity for unit tests where a write happens without a token.
#[cfg(test)]
pub fn test_identity() -> TokenIdentity {
    use kbmcp_auth::Scope;
    use kbmcp_auth::scope::Scopes;
    TokenIdentity {
        token_id: "testtest".to_owned(),
        token_name: "test".to_owned(),
        scopes: Scopes::new(vec![Scope::KbWrite]),
    }
}

/// Read the live identity passed via the request extensions, falling back to
/// a placeholder when missing (which only happens in test or admin contexts;
/// the surrounding scope check in `KbMcpHandler::call_tool` rejects unauth
/// callers before dispatch).
pub fn identity_or_anonymous(identity: Option<TokenIdentity>) -> TokenIdentity {
    use kbmcp_auth::scope::Scopes;
    identity.unwrap_or_else(|| TokenIdentity {
        token_id: "anonymous".to_owned(),
        token_name: "anonymous".to_owned(),
        scopes: Scopes::new(vec![]),
    })
}
