mod date;
mod error;
mod ping;
mod structured;
mod views;

pub mod inbox;
pub mod journal;
pub mod kb;
pub mod people;
pub mod projects;
pub mod stubs;
pub mod tasks;
pub mod write;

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

use crate::write::WriteCtx;
use crate::write::context::identity_or_anonymous;

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Read-only tool names. Used for scope mapping and startup logging.
pub const READ_TOOLS: &[&str] = &[
    "kb.ping",
    "kb.search",
    "kb.list",
    "kb.get",
    "tasks.list_due",
    "journal.get_today",
    "people.get",
    "inbox.list",
];

/// Non-stub write tool names. Used for scope mapping and startup logging.
/// Stub tool names live in `stubs::STUB_TOOLS` and are also write-scoped.
pub const WRITE_TOOLS: &[&str] = &[
    "inbox.capture",
    "tasks.create",
    "tasks.update",
    "tasks.complete",
    "journal.get_or_create_today",
    "journal.append",
    "projects.create",
    "projects.update_status",
    "projects.append_note",
    "people.create",
    "people.append_note",
];

/// Tool name → required scope. Read tools require `kb:read`; write tools
/// require `kb:write`. Stubs require `kb:write` so unauth callers do not get
/// to enumerate them.
fn required_scope(tool_name: &str) -> Scope {
    if is_write_tool(tool_name) {
        Scope::KbWrite
    } else {
        Scope::KbRead
    }
}

fn is_write_tool(tool_name: &str) -> bool {
    WRITE_TOOLS.contains(&tool_name) || stubs::STUB_TOOLS.iter().any(|(name, _)| *name == tool_name)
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
    write_ctx: Option<WriteCtx>,
    #[allow(dead_code)]
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl KbMcpHandler {
    /// Read-only constructor (legacy / tests).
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
            write_ctx: None,
            tool_router: Self::tool_router(),
        }
    }

    /// Full constructor including a write pipeline + templates cache. The
    /// server binary uses this; tests for read tools may keep using `new`.
    pub fn new_with_write(
        server_version: String,
        root: Arc<Root>,
        index: Arc<Index>,
        write_ctx: WriteCtx,
    ) -> Self {
        let journal_tz = write_ctx.journal_tz.clone();
        Self {
            server_version,
            index,
            root,
            journal_tz,
            write_ctx: Some(write_ctx),
            tool_router: Self::tool_router(),
        }
    }

    fn write_ctx(&self) -> Result<&WriteCtx, ErrorData> {
        self.write_ctx.as_ref().ok_or_else(|| {
            ErrorData::new(
                ErrorCode::INTERNAL_ERROR,
                "write pipeline is not configured on this server instance".to_owned(),
                None::<serde_json::Value>,
            )
        })
    }

    #[rmcp::tool(
        name = "kb.ping",
        description = "Health-check: returns server version and current time"
    )]
    fn kb_ping(&self) -> Result<CallToolResult, ErrorData> {
        Ok(ping::ping(&self.server_version))
    }

    // --- read tools -------------------------------------------------------

    #[rmcp::tool(
        name = "kb.search",
        description = "Full-text search over entities and tasks. Returns ranked hits."
    )]
    async fn kb_search(
        &self,
        Parameters(args): Parameters<kb::search::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        kb::search::run(&self.index, args).await
    }

    #[rmcp::tool(
        name = "kb.list",
        description = "List entities of a given kind. Returns Page<EntitySummary>."
    )]
    async fn kb_list(
        &self,
        Parameters(args): Parameters<kb::list::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        kb::list::run(&self.index, args).await
    }

    #[rmcp::tool(
        name = "kb.get",
        description = "Fetch an entity by path OR {kind, slug}. Returns null when missing."
    )]
    async fn kb_get(
        &self,
        Parameters(args): Parameters<kb::get::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        kb::get::run(&self.index, args).await
    }

    #[rmcp::tool(
        name = "tasks.list_due",
        description = "List tasks by due-date scope (today / overdue / upcoming / range)."
    )]
    async fn tasks_list_due(
        &self,
        Parameters(args): Parameters<tasks::list_due::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        tasks::list_due::run(&self.index, args).await
    }

    #[rmcp::tool(
        name = "journal.get_today",
        description = "Read-only fetch of today's journal entry. Returns null when missing."
    )]
    async fn journal_get_today(
        &self,
        Parameters(args): Parameters<journal::get_today::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        journal::get_today::run(&self.index, &self.journal_tz, args).await
    }

    #[rmcp::tool(
        name = "people.get",
        description = "Fetch one person by exact slug OR fuzzy name."
    )]
    async fn people_get(
        &self,
        Parameters(args): Parameters<people::get::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        people::get::run(&self.index, args).await
    }

    #[rmcp::tool(
        name = "inbox.list",
        description = "List inbox items, newest first. Supports limit / since / cursor."
    )]
    async fn inbox_list(
        &self,
        Parameters(args): Parameters<inbox::list::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        inbox::list::run(&self.index, args).await
    }

    // --- write tools ------------------------------------------------------

    #[rmcp::tool(
        name = "inbox.capture",
        description = "Append a new inbox note. Returns commit + diff and the created entity."
    )]
    async fn inbox_capture(
        &self,
        Parameters(args): Parameters<inbox::capture::Args>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let id = identity_or_anonymous(extract_identity(&context));
        inbox::capture::run(self.write_ctx()?, id, args).await
    }

    #[rmcp::tool(
        name = "tasks.create",
        description = "Create a task under a project / area / journal page. Returns the new id_marker."
    )]
    async fn tasks_create(
        &self,
        Parameters(args): Parameters<tasks::create::Args>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let id = identity_or_anonymous(extract_identity(&context));
        tasks::create::run(self.write_ctx()?, id, args).await
    }

    #[rmcp::tool(
        name = "tasks.update",
        description = "Update task fields by id_marker with expected_sha optimistic concurrency."
    )]
    async fn tasks_update(
        &self,
        Parameters(args): Parameters<tasks::update::Args>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let id = identity_or_anonymous(extract_identity(&context));
        tasks::update::run(self.write_ctx()?, id, args).await
    }

    #[rmcp::tool(
        name = "tasks.complete",
        description = "Mark a task complete; recurrence rules generate the next occurrence."
    )]
    async fn tasks_complete(
        &self,
        Parameters(args): Parameters<tasks::complete::Args>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let id = identity_or_anonymous(extract_identity(&context));
        tasks::complete::run(self.write_ctx()?, id, args).await
    }

    #[rmcp::tool(
        name = "journal.get_or_create_today",
        description = "Fetch today's journal, creating it from templates/daily.md if absent."
    )]
    async fn journal_get_or_create_today(
        &self,
        Parameters(args): Parameters<journal::get_or_create_today::Args>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let id = identity_or_anonymous(extract_identity(&context));
        journal::get_or_create_today::run(self.write_ctx()?, id, args).await
    }

    #[rmcp::tool(
        name = "journal.append",
        description = "Append a paragraph (or heading + body) to a journal entry."
    )]
    async fn journal_append(
        &self,
        Parameters(args): Parameters<journal::append::Args>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let id = identity_or_anonymous(extract_identity(&context));
        journal::append::run(self.write_ctx()?, id, args).await
    }

    #[rmcp::tool(
        name = "projects.create",
        description = "Create projects/<slug>.md from templates/project.md. Errors on collision."
    )]
    async fn projects_create(
        &self,
        Parameters(args): Parameters<projects::create::Args>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let id = identity_or_anonymous(extract_identity(&context));
        projects::create::run(self.write_ctx()?, id, args).await
    }

    #[rmcp::tool(
        name = "projects.update_status",
        description = "Update project frontmatter status. status=done requires confirm and archives."
    )]
    async fn projects_update_status(
        &self,
        Parameters(args): Parameters<projects::update_status::Args>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let id = identity_or_anonymous(extract_identity(&context));
        projects::update_status::run(self.write_ctx()?, id, args).await
    }

    #[rmcp::tool(
        name = "projects.append_note",
        description = "Append a dated note under the project's ## Notes section."
    )]
    async fn projects_append_note(
        &self,
        Parameters(args): Parameters<projects::append_note::Args>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let id = identity_or_anonymous(extract_identity(&context));
        projects::append_note::run(self.write_ctx()?, id, args).await
    }

    #[rmcp::tool(
        name = "people.create",
        description = "Create people/<slug>.md from templates/person.md."
    )]
    async fn people_create(
        &self,
        Parameters(args): Parameters<people::create::Args>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let id = identity_or_anonymous(extract_identity(&context));
        people::create::run(self.write_ctx()?, id, args).await
    }

    #[rmcp::tool(
        name = "people.append_note",
        description = "Append a dated note under the person's ## Notes section."
    )]
    async fn people_append_note(
        &self,
        Parameters(args): Parameters<people::append_note::Args>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let id = identity_or_anonymous(extract_identity(&context));
        people::append_note::run(self.write_ctx()?, id, args).await
    }

    // --- stubs ------------------------------------------------------------

    #[rmcp::tool(name = "areas.create", description = "Stub — post-launch.")]
    async fn areas_create(
        &self,
        Parameters(_): Parameters<stubs::AreasCreateArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        stubs::run_stub("areas.create")
    }

    #[rmcp::tool(name = "areas.update_status", description = "Stub — post-launch.")]
    async fn areas_update_status(
        &self,
        Parameters(_): Parameters<stubs::AreasUpdateStatusArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        stubs::run_stub("areas.update_status")
    }

    #[rmcp::tool(name = "areas.append_note", description = "Stub — post-launch.")]
    async fn areas_append_note(
        &self,
        Parameters(_): Parameters<stubs::AreasAppendNoteArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        stubs::run_stub("areas.append_note")
    }

    #[rmcp::tool(name = "reference.create", description = "Stub — post-launch.")]
    async fn reference_create(
        &self,
        Parameters(_): Parameters<stubs::ReferenceCreateArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        stubs::run_stub("reference.create")
    }

    #[rmcp::tool(name = "reference.append_note", description = "Stub — post-launch.")]
    async fn reference_append_note(
        &self,
        Parameters(_): Parameters<stubs::ReferenceAppendNoteArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        stubs::run_stub("reference.append_note")
    }

    #[rmcp::tool(name = "tasks.move", description = "Stub — post-launch.")]
    async fn tasks_move(
        &self,
        Parameters(_): Parameters<stubs::TasksMoveArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        stubs::run_stub("tasks.move")
    }

    #[rmcp::tool(name = "kb.backlinks", description = "Stub — post-launch.")]
    async fn kb_backlinks(
        &self,
        Parameters(_): Parameters<stubs::KbBacklinksArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        stubs::run_stub("kb.backlinks")
    }

    #[rmcp::tool(name = "kb.related", description = "Stub — post-launch.")]
    async fn kb_related(
        &self,
        Parameters(_): Parameters<stubs::KbRelatedArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        stubs::run_stub("kb.related")
    }

    #[rmcp::tool(name = "kb.git_log", description = "Stub — post-launch.")]
    async fn kb_git_log(
        &self,
        Parameters(_): Parameters<stubs::KbGitLogArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        stubs::run_stub("kb.git_log")
    }

    #[rmcp::tool(name = "kb.diff_preview", description = "Stub — post-launch.")]
    async fn kb_diff_preview(
        &self,
        Parameters(_): Parameters<stubs::KbDiffPreviewArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        stubs::run_stub("kb.diff_preview")
    }

    #[rmcp::tool(name = "archive.move", description = "Stub — post-launch.")]
    async fn archive_move(
        &self,
        Parameters(_): Parameters<stubs::ArchiveMoveArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        stubs::run_stub("archive.move")
    }

    #[rmcp::tool(name = "archive.restore", description = "Stub — post-launch.")]
    async fn archive_restore(
        &self,
        Parameters(_): Parameters<stubs::ArchiveRestoreArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        stubs::run_stub("archive.restore")
    }
}

#[tool_handler]
impl ServerHandler for KbMcpHandler {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("kb-mcp", &self.server_version))
            .with_protocol_version(ProtocolVersion::V_2025_03_26)
            .with_instructions(
                "Knowledge-base MCP server. Read: kb.search, kb.list, kb.get, \
                 tasks.list_due, journal.get_today, people.get, inbox.list. \
                 Write: inbox.capture, tasks.{create,update,complete}, \
                 journal.{get_or_create_today,append}, \
                 projects.{create,update_status,append_note}, \
                 people.{create,append_note}. Stubs return not_implemented."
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
