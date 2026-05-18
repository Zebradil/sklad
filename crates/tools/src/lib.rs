mod date;
mod error;
mod ping;
mod structured;
mod views;

pub mod inbox;
pub mod journal;
pub mod kb;
pub mod people;
pub mod tasks;

use std::sync::Arc;

use kbmcp_auth::{Scope, TokenIdentity};
use kbmcp_storage::fs::Root;
use kbmcp_storage::index::Index;
use rmcp::ErrorData;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::tool::ToolCallContext;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::*;
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler, tool_handler, tool_router};

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Map a tool name to the scope required to call it. Unknown tools also map to
/// `KbRead`: `call_tool` checks this scope before dispatch, so callers holding
/// `kb:read` proceed to dispatch (which then returns tool-not-found), while
/// callers lacking `kb:read` are rejected up-front with `forbidden` — the
/// unknown-tool name is not leaked to under-scoped callers.
fn required_scope(_tool_name: &str) -> Scope {
    // All v1 read-only tools require kb:read. Sub-plan 06+ will extend this
    // for write/admin tools.
    Scope::KbRead
}

fn extract_identity(context: &RequestContext<RoleServer>) -> Option<TokenIdentity> {
    let parts = context.extensions.get::<http::request::Parts>()?;
    parts.extensions.get::<TokenIdentity>().cloned()
}

#[derive(Clone)]
pub struct KbMcpHandler {
    server_version: String,
    index: Arc<Index>,
    #[allow(dead_code)]
    root: Arc<Root>,
    journal_tz: String,
    #[allow(dead_code)]
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl KbMcpHandler {
    pub fn new(
        server_version: String,
        root: Arc<Root>,
        index: Arc<Index>,
        journal_tz: String,
    ) -> Self {
        Self {
            server_version,
            index,
            root,
            journal_tz,
            tool_router: Self::tool_router(),
        }
    }

    #[rmcp::tool(
        name = "kb.ping",
        description = "Health-check: returns server version and current time"
    )]
    fn kb_ping(&self) -> Result<CallToolResult, ErrorData> {
        Ok(ping::ping(&self.server_version))
    }

    #[rmcp::tool(
        name = "kb.search",
        description = "Full-text search over entities and tasks in the knowledge base. \
                       Returns ranked hits with snippets and the entity's git blob_sha. \
                       Cursor pagination is not yet implemented; use `limit` to widen results."
    )]
    async fn kb_search(
        &self,
        Parameters(args): Parameters<kb::search::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        kb::search::run(&self.index, args).await
    }

    #[rmcp::tool(
        name = "kb.list",
        description = "List entities of a given kind with optional status / tag / since filters. \
                       Passing `kind=\"project\"` also includes `project_dir` entries (same for `area`). \
                       Returns a Page<EntitySummary>; pass back `next_cursor` for the next page. \
                       Cursors are opaque strings keyed to the kind + sort order; reusing one with a \
                       different filter set is undefined."
    )]
    async fn kb_list(
        &self,
        Parameters(args): Parameters<kb::list::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        kb::list::run(&self.index, args).await
    }

    #[rmcp::tool(
        name = "kb.get",
        description = "Fetch a single entity by `path` OR by `{kind, slug}`. \
                       Returns null when not found, or an EntityView with full frontmatter, body, \
                       per-kind structured projection, and the git `blob_sha` (used for optimistic \
                       concurrency in write tools)."
    )]
    async fn kb_get(
        &self,
        Parameters(args): Parameters<kb::get::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        kb::get::run(&self.index, args).await
    }

    #[rmcp::tool(
        name = "tasks.list_due",
        description = "List tasks by due-date scope: today / overdue / upcoming{days?} / range{from,to}. \
                       Today is computed in UTC. Defaults: limit=50, include_done=false, upcoming days=7. \
                       Returned `id_marker` (when present) is the obsidian-tasks 🆔 marker used by write tools. \
                       The `cursor` argument is reserved for future pagination; passing it currently returns \
                       invalid-args (-32602)."
    )]
    async fn tasks_list_due(
        &self,
        Parameters(args): Parameters<tasks::list_due::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        tasks::list_due::run(&self.index, args).await
    }

    #[rmcp::tool(
        name = "journal.get_today",
        description = "Read-only fetch of the journal entry for `date` (defaults to today in the \
                       configured `journal_tz`, falling back to UTC). Returns null if the entry \
                       does not exist; creation is provided by `journal.get_or_create_today` (sub-plan 07)."
    )]
    async fn journal_get_today(
        &self,
        Parameters(args): Parameters<journal::get_today::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        journal::get_today::run(&self.index, &self.journal_tz, args).await
    }

    #[rmcp::tool(
        name = "people.get",
        description = "Fetch one person by exact `slug` OR by fuzzy `name` (trigram-Dice, \
                       threshold 0.55). Returns null when nothing matches. Exactly one of \
                       `slug` or `name` must be supplied."
    )]
    async fn people_get(
        &self,
        Parameters(args): Parameters<people::get::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        people::get::run(&self.index, args).await
    }

    #[rmcp::tool(
        name = "inbox.list",
        description = "List current inbox items, newest first (by `captured`). Supports `limit`, \
                       `since` (ISO date), and `cursor` pagination."
    )]
    async fn inbox_list(
        &self,
        Parameters(args): Parameters<inbox::list::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        inbox::list::run(&self.index, args).await
    }
}

#[tool_handler]
impl ServerHandler for KbMcpHandler {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("kb-mcp", &self.server_version))
            .with_protocol_version(ProtocolVersion::V_2025_03_26)
            .with_instructions(
                "Knowledge-base MCP server. Use kb.ping to verify connectivity. \
                 Read tools: kb.search, kb.list, kb.get, tasks.list_due, \
                 journal.get_today, people.get, inbox.list."
                    .to_owned(),
            )
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let tool_name = request.name.to_string();
        let scope = required_scope(&tool_name);
        let identity = extract_identity(&context);

        let (token_id, token_name, scopes_granted) = match &identity {
            Some(id) => (
                id.token_id.as_str(),
                id.token_name.as_str(),
                id.scopes.to_space_separated(),
            ),
            None => ("anonymous", "anonymous", String::new()),
        };

        match &identity {
            Some(id) => {
                if !id.scopes.contains(scope) {
                    tracing::warn!(
                        %token_id,
                        tool = %tool_name,
                        required_scope = %scope,
                        scopes_granted = %scopes_granted,
                        "insufficient scope",
                    );
                    tracing::info!(
                        %token_id,
                        %token_name,
                        %scopes_granted,
                        tool = %tool_name,
                        duration_ms = 0_u64,
                        outcome = "forbidden",
                        error_code = Some(-32001),
                        "tool call",
                    );
                    return Err(ErrorData::new(
                        ErrorCode(-32001),
                        format!("forbidden: tool {tool_name} requires scope {scope}"),
                        None::<serde_json::Value>,
                    ));
                }
            }
            None => {
                tracing::warn!(tool = %tool_name, "no identity present — rejecting call");
                tracing::info!(
                    %token_id,
                    %token_name,
                    %scopes_granted,
                    tool = %tool_name,
                    duration_ms = 0_u64,
                    outcome = "unauthorized",
                    error_code = Some(-32000),
                    "tool call",
                );
                return Err(ErrorData::new(
                    ErrorCode(-32000),
                    "unauthorized: no authentication token provided".to_owned(),
                    None::<serde_json::Value>,
                ));
            }
        }

        let start = std::time::Instant::now();
        let tcc = ToolCallContext::new(self, request, context);
        let result = self.tool_router.call(tcc).await;
        let duration_ms = start.elapsed().as_millis() as u64;

        let (outcome, error_code) = match &result {
            Ok(r) if r.is_error.unwrap_or(false) => ("tool_error", None),
            Ok(_) => ("success", None),
            Err(e) => ("error", Some(e.code.0)),
        };

        tracing::info!(
            %token_id,
            %token_name,
            %scopes_granted,
            tool = %tool_name,
            duration_ms,
            outcome,
            error_code,
            "tool call",
        );

        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn test_handler() -> KbMcpHandler {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("inbox")).unwrap();
        let root = Arc::new(Root::new(dir.path().to_path_buf()).unwrap());
        let index = Arc::new(Index::open_in_memory().await.unwrap());
        KbMcpHandler::new("0.0.1-test".into(), root, index, "UTC".into())
    }

    #[test]
    fn version_is_non_empty() {
        assert!(!version().is_empty());
    }

    #[tokio::test]
    async fn handler_has_correct_server_info() {
        let handler = test_handler().await;
        let info = handler.get_info();
        assert_eq!(info.server_info.name, "kb-mcp");
    }
}
