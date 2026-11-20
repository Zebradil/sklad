mod date;
mod error;
mod ping;
mod schema;
mod structured;
mod views;

pub mod archive;
pub mod areas;
pub mod inbox;
pub mod journal;
pub mod kb;
pub mod people;
pub mod projects;
pub mod reference;
pub mod share;
pub mod stubs;
pub mod tasks;
pub mod write;

use std::sync::Arc;

use kbmcp_auth::{Scope, TokenIdentity};
use kbmcp_storage::fs::Root;
use kbmcp_storage::index::Index;
use rmcp::ErrorData;
use sha2::Digest;

use crate::kb::health::HealthState;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::tool::ToolCallContext;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::*;
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler, tool_handler, tool_router};

use crate::share::ShareCtx;
use crate::write::WriteCtx;
use crate::write::context::identity_or_anonymous;

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Read-only tool names. Used for scope mapping and startup logging.
pub const READ_TOOLS: &[&str] = &[
    "kb_ping",
    "kb_search",
    "kb_list",
    "kb_kinds",
    "kb_get",
    "tasks_list_due",
    "journal_get_today",
    "people_get",
    "inbox_list",
    "kb_backlinks",
    "kb_related",
    "kb_git_log",
];

/// Admin-scoped tools (require `kb:admin`).
pub const ADMIN_TOOLS: &[&str] = &["kb_health", "archive_move", "archive_restore"];

/// Non-stub write tool names. Used for scope mapping and startup logging.
/// Stub tool names live in `stubs::STUB_TOOLS` and are also write-scoped.
pub const WRITE_TOOLS: &[&str] = &[
    "inbox_capture",
    "tasks_create",
    "tasks_update",
    "tasks_complete",
    "journal_get_or_create_today",
    "journal_append",
    "projects_create",
    "projects_update_status",
    "projects_append_note",
    "people_create",
    "people_append_note",
    "areas_create",
    "areas_update_status",
    "areas_append_note",
    "reference_create",
    "reference_append_note",
    "tasks_move",
    "kb_diff_preview",
    "share_create",
    "share_list",
    "share_revoke",
];

/// Tool name → required scope. Read tools require `kb:read`; write tools
/// require `kb:write`. Stubs require `kb:write` so unauth callers do not get
/// to enumerate them.
fn required_scope(tool_name: &str) -> Scope {
    if ADMIN_TOOLS.contains(&tool_name) {
        Scope::KbAdmin
    } else if is_write_tool(tool_name) {
        Scope::KbWrite
    } else {
        Scope::KbRead
    }
}

fn is_write_tool(tool_name: &str) -> bool {
    WRITE_TOOLS.contains(&tool_name) || stubs::STUB_TOOLS.iter().any(|(name, _)| *name == tool_name)
}

/// Bounded label value for the `tool` Prometheus label. User-supplied tool
/// names that don't match any registered tool collapse to `"unknown"` so a
/// misbehaving client cannot mint unbounded label cardinality.
fn metric_tool_label(tool_name: &str) -> &'static str {
    if let Some(n) = READ_TOOLS.iter().find(|n| **n == tool_name) {
        n
    } else if let Some(n) = WRITE_TOOLS.iter().find(|n| **n == tool_name) {
        n
    } else if let Some(n) = ADMIN_TOOLS.iter().find(|n| **n == tool_name) {
        n
    } else if let Some((name, _)) = stubs::STUB_TOOLS.iter().find(|(n, _)| *n == tool_name) {
        name
    } else {
        "unknown"
    }
}

/// Server instructions, assembled from the tool-name constants so a tool added
/// to one of them can never go unadvertised.
fn instructions() -> String {
    let stubs = match stubs::STUB_TOOLS {
        [] => String::new(),
        tools => format!(
            "Registered but not implemented yet, these return not_implemented: {}.\n",
            tools
                .iter()
                .map(|(name, _)| *name)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    format!(
        "Knowledge-base MCP server over a git-backed Markdown KB, organised PARA-style: \
         projects, areas, reference, people, journal, inbox, and tasks embedded in those files.\n\
         \n\
         Read (scope kb:read): {read}.\n\
         Write (scope kb:write): {write}.\n\
         Admin (scope kb:admin): {admin}.\n\
         {stubs}\
         \n\
         Writing notes: `reference_create` takes an optional `body` that lands verbatim \
         under the title, so a whole note is one call and one commit — prefer it over \
         create-then-append. The `*_append_note` tools are for adding to an existing \
         entity over time: each call files its text under a dated `### ` entry in that \
         entity's `## Notes` section and demotes the text's own headings to fit beneath it. \
         `tags` passed to any `*_create` tool always reach the frontmatter, whatever the \
         KB's template does.\n\
         \n\
         Searching: `kb_search` requires every term to match; when that finds nothing it \
         retries once matching any term by prefix. Terms are stemmed. Use `kb_list` to \
         enumerate a kind, `kb_related` for shared-tag neighbours, `kb_backlinks` for \
         inbound links.\n\
         \n\
         Every write commits to git. Pass `dry_run: true` to any write tool to get the \
         diff back without committing, and `expected_sha` to make an edit fail on a \
         concurrent change rather than clobber it.\n\
         \n\
         Where writes land: the KB is this server's own git clone, not any checkout on \
         the user's machine. When the server is configured to sync, it pushes each \
         commit to its git remote before the write returns and periodically pulls from \
         it; other checkouts see a write only after that push and their own `git pull`. \
         A write's `commit_sha` confirms the commit on the server; `pushed: true` \
         confirms it reached the remote. `pushed: false` means the write is saved but \
         not yet visible elsewhere: tell the user so, rather than reporting it as \
         saved to their checkout. No `pushed` field means the server does not sync.",
        read = READ_TOOLS.join(", "),
        write = WRITE_TOOLS.join(", "),
        admin = ADMIN_TOOLS.join(", "),
    )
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
    share_ctx: Option<ShareCtx>,
    health: Option<Arc<HealthState>>,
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
            share_ctx: None,
            health: None,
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
        health: Option<Arc<HealthState>>,
    ) -> Self {
        let journal_tz = write_ctx.journal_tz.clone();
        Self {
            server_version,
            index,
            root,
            journal_tz,
            write_ctx: Some(write_ctx),
            share_ctx: None,
            health,
            tool_router: Self::tool_router(),
        }
    }

    /// Enable the `share_*` tools. Left off when the HTML surface is
    /// disabled: a link nothing can serve is worse than no link.
    #[must_use]
    pub fn with_shares(mut self, share_ctx: ShareCtx) -> Self {
        self.share_ctx = Some(share_ctx);
        self
    }

    fn share_ctx(&self) -> Result<&ShareCtx, ErrorData> {
        self.share_ctx.as_ref().ok_or_else(share::not_configured)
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
        name = "kb_ping",
        description = "Health-check: returns server version and current time"
    )]
    fn kb_ping(&self) -> Result<CallToolResult, ErrorData> {
        Ok(ping::ping(&self.server_version))
    }

    // --- admin tools ------------------------------------------------------

    #[rmcp::tool(
        name = "kb_health",
        description = "Admin: structured server status (version, uptime, repo head, watcher lag, last write)."
    )]
    async fn kb_health(&self) -> Result<CallToolResult, ErrorData> {
        let health = self.health.as_ref().ok_or_else(|| {
            ErrorData::new(
                ErrorCode::INTERNAL_ERROR,
                "kb_health is not configured on this server instance".to_owned(),
                None::<serde_json::Value>,
            )
        })?;
        kb::health::run(&self.index, health).await
    }

    // --- read tools -------------------------------------------------------

    #[rmcp::tool(
        name = "kb_search",
        description = "Full-text search over entities and tasks. Returns ranked hits."
    )]
    async fn kb_search(
        &self,
        Parameters(args): Parameters<kb::search::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        kb::search::run(&self.index, args).await
    }

    #[rmcp::tool(
        name = "kb_list",
        description = "List entities of a given kind. Returns Page<EntitySummary>."
    )]
    async fn kb_list(
        &self,
        Parameters(args): Parameters<kb::list::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        kb::list::run(&self.index, args).await
    }

    #[rmcp::tool(
        name = "kb_kinds",
        description = "List every entity kind accepted by kb_list / kb_search, with descriptions and alias expansion."
    )]
    async fn kb_kinds(&self) -> Result<CallToolResult, ErrorData> {
        kb::kinds::run().await
    }

    #[rmcp::tool(
        name = "kb_get",
        description = "Fetch an entity by path OR {kind, slug}. Returns null when missing."
    )]
    async fn kb_get(
        &self,
        Parameters(args): Parameters<kb::get::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        kb::get::run(&self.index, args).await
    }

    #[rmcp::tool(
        name = "tasks_list_due",
        description = "List tasks by due-date scope (today / overdue / upcoming / range)."
    )]
    async fn tasks_list_due(
        &self,
        Parameters(args): Parameters<tasks::list_due::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        tasks::list_due::run(&self.index, args).await
    }

    #[rmcp::tool(
        name = "journal_get_today",
        description = "Read-only fetch of today's journal entry. Returns null when missing."
    )]
    async fn journal_get_today(
        &self,
        Parameters(args): Parameters<journal::get_today::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        journal::get_today::run(&self.index, &self.journal_tz, args).await
    }

    #[rmcp::tool(
        name = "people_get",
        description = "Fetch one person by exact slug OR fuzzy name."
    )]
    async fn people_get(
        &self,
        Parameters(args): Parameters<people::get::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        people::get::run(&self.index, args).await
    }

    #[rmcp::tool(
        name = "inbox_list",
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
        name = "inbox_capture",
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
        name = "tasks_create",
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
        name = "tasks_update",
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
        name = "tasks_complete",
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
        name = "journal_get_or_create_today",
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
        name = "journal_append",
        description = "Append a paragraph (or heading + body) to a journal entry. Auto-creates the day's entry from templates/daily.md if it doesn't exist yet, so no separate journal_get_or_create_today call is needed first. Passing expected_sha for a non-existent day returns a conflict."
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
        name = "projects_create",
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
        name = "projects_update_status",
        description = "Update project frontmatter status (folder projects: their index.md). status=done requires confirm and archives; folder projects cannot be archived here."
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
        name = "projects_append_note",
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
        name = "people_create",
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
        name = "people_append_note",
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

    // --- areas (write) ----------------------------------------------------

    #[rmcp::tool(
        name = "areas_create",
        description = "Create areas/<slug>.md from templates/area.md. Errors on collision."
    )]
    async fn areas_create(
        &self,
        Parameters(args): Parameters<areas::create::Args>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let id = identity_or_anonymous(extract_identity(&context));
        areas::create::run(self.write_ctx()?, id, args).await
    }

    #[rmcp::tool(
        name = "areas_update_status",
        description = "Update area frontmatter status (folder areas: their index.md). status=done requires confirm and archives; folder areas cannot be archived here."
    )]
    async fn areas_update_status(
        &self,
        Parameters(args): Parameters<areas::update_status::Args>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let id = identity_or_anonymous(extract_identity(&context));
        areas::update_status::run(self.write_ctx()?, id, args).await
    }

    #[rmcp::tool(
        name = "areas_append_note",
        description = "Append a dated note under the area's ## Notes section."
    )]
    async fn areas_append_note(
        &self,
        Parameters(args): Parameters<areas::append_note::Args>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let id = identity_or_anonymous(extract_identity(&context));
        areas::append_note::run(self.write_ctx()?, id, args).await
    }

    // --- reference (write) ------------------------------------------------

    #[rmcp::tool(
        name = "reference_create",
        description = "Create reference/<slug>.md (nested slug allowed) from templates/reference.md. Pass `body` to write the note's content in the same commit."
    )]
    async fn reference_create(
        &self,
        Parameters(args): Parameters<reference::create::Args>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let id = identity_or_anonymous(extract_identity(&context));
        reference::create::run(self.write_ctx()?, id, args).await
    }

    #[rmcp::tool(
        name = "reference_append_note",
        description = "Append a dated note under the reference note's ## Notes section."
    )]
    async fn reference_append_note(
        &self,
        Parameters(args): Parameters<reference::append_note::Args>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let id = identity_or_anonymous(extract_identity(&context));
        reference::append_note::run(self.write_ctx()?, id, args).await
    }

    // --- tasks_move (write) -----------------------------------------------

    #[rmcp::tool(
        name = "tasks_move",
        description = "Move a task line from one parent entity's ## Tasks section to another's."
    )]
    async fn tasks_move(
        &self,
        Parameters(args): Parameters<tasks::move_::Args>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let id = identity_or_anonymous(extract_identity(&context));
        tasks::move_::run(self.write_ctx()?, id, args).await
    }

    // --- kb read helpers --------------------------------------------------

    #[rmcp::tool(
        name = "kb_backlinks",
        description = "Find entities whose body references a target via wikilinks or markdown links."
    )]
    async fn kb_backlinks(
        &self,
        Parameters(args): Parameters<kb::backlinks::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        kb::backlinks::run(&self.index, args).await
    }

    #[rmcp::tool(
        name = "kb_related",
        description = "Find entities related to a source entity, ranked by shared-tag overlap."
    )]
    async fn kb_related(
        &self,
        Parameters(args): Parameters<kb::related::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        kb::related::run(&self.index, args).await
    }

    #[rmcp::tool(
        name = "kb_git_log",
        description = "Recent commit history of the KB repo, optionally filtered to a path."
    )]
    async fn kb_git_log(
        &self,
        Parameters(args): Parameters<kb::git_log::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        kb::git_log::run(&self.root, args).await
    }

    // --- kb_diff_preview (write) ------------------------------------------

    // --- share tools ------------------------------------------------------

    #[rmcp::tool(
        name = "share_create",
        description = "Mint a share link for one KB page. Returns the URL to send. Writes a registry row only — no commit."
    )]
    async fn share_create(
        &self,
        Parameters(args): Parameters<share::create::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        share::create::run(self.share_ctx()?, &self.root, args).await
    }

    #[rmcp::tool(
        name = "share_list",
        description = "List share links with their page, label, URL, creation and last-used time."
    )]
    async fn share_list(
        &self,
        Parameters(args): Parameters<share::list::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        share::list::run(self.share_ctx()?, args).await
    }

    #[rmcp::tool(
        name = "share_revoke",
        description = "Revoke a share link by id. Takes effect immediately; no commit, no key rotation."
    )]
    async fn share_revoke(
        &self,
        Parameters(args): Parameters<share::revoke::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        share::revoke::run(self.share_ctx()?, args).await
    }

    #[rmcp::tool(
        name = "kb_diff_preview",
        description = "Preview the unified diff of a full-content write without committing."
    )]
    async fn kb_diff_preview(
        &self,
        Parameters(args): Parameters<kb::diff_preview::Args>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let id = identity_or_anonymous(extract_identity(&context));
        kb::diff_preview::run(self.write_ctx()?, id, args).await
    }

    // --- archive (admin) --------------------------------------------------

    #[rmcp::tool(
        name = "archive_move",
        description = "Move an entity to archive/<path>. Destructive; requires confirm=true."
    )]
    async fn archive_move(
        &self,
        Parameters(args): Parameters<archive::move_::Args>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let id = identity_or_anonymous(extract_identity(&context));
        archive::move_::run(self.write_ctx()?, id, args).await
    }

    #[rmcp::tool(
        name = "archive_restore",
        description = "Restore an entity from archive/<path> back to its original path."
    )]
    async fn archive_restore(
        &self,
        Parameters(args): Parameters<archive::restore::Args>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let id = identity_or_anonymous(extract_identity(&context));
        archive::restore::run(self.write_ctx()?, id, args).await
    }
}

#[tool_handler]
impl ServerHandler for KbMcpHandler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("kb-mcp", &self.server_version))
            .with_protocol_version(ProtocolVersion::V_2025_03_26)
            .with_instructions(instructions())
    }

    /// Advertise tools with fully self-contained input/output schemas: every
    /// `$ref`/`$defs` is inlined. Claude.ai's connector does not resolve
    /// `$defs`, so a referenced enum/struct param (e.g. `kind`, `priority`,
    /// `parent`, `scope`, `patch`) would otherwise be shipped with a missing
    /// type and rejected (`-32602 invalid type: boolean true`). Overriding
    /// `list_tools` suppresses the `#[tool_handler]`-generated default.
    ///
    /// The result also carries the SEP-2549 cache hints. rmcp leaves
    /// `ttlMs`/`cacheScope` unset by default, but clients speaking protocol
    /// 2026-07-28 (e.g. Claude Code) require both and reject the whole result
    /// without them. `0`/`private` mirrors rmcp's own non-cacheable default
    /// for `server/discover`: always revalidate, never share across users.
    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let tools = self
            .tool_router
            .list_all()
            .into_iter()
            .map(|mut tool| {
                tool.input_schema = Arc::new(schema::inline_defs(&tool.input_schema));
                if let Some(out) = tool.output_schema.as_ref() {
                    tool.output_schema = Some(Arc::new(schema::inline_defs(out)));
                }
                tool
            })
            .collect();
        Ok(ListToolsResult::with_all_items(tools)
            .with_ttl_ms(0)
            .with_cache_scope(CacheScope::Private))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let tool_name = request.name.to_string();
        let metric_tool = metric_tool_label(&tool_name);
        let scope = required_scope(&tool_name);
        let identity = extract_identity(&context);

        // Hash the normalized JSON args once — used in audit logs as
        // `args_sha`, so an operator can correlate request lines without
        // logging raw payloads. The raw body itself is left at TRACE level
        // inside per-tool handlers.
        let args_sha = compute_args_sha(request.arguments.as_ref());
        let request_id = generate_request_id();
        let dry_run_flag = request
            .arguments
            .as_ref()
            .and_then(|m| m.get("dry_run"))
            .and_then(|v| v.as_bool());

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
                        %request_id,
                        %token_id,
                        tool = %tool_name,
                        required_scope = %scope,
                        scopes_granted = %scopes_granted,
                        "insufficient scope",
                    );
                    metrics::counter!(
                        "kbmcp_requests_total",
                        "outcome" => "forbidden",
                    )
                    .increment(1);
                    metrics::counter!(
                        "kbmcp_tool_calls_total",
                        "tool" => metric_tool,
                        "outcome" => "forbidden",
                    )
                    .increment(1);
                    tracing::info!(
                        %request_id,
                        %token_id,
                        %token_name,
                        %scopes_granted,
                        tool = %tool_name,
                        %args_sha,
                        duration_ms = 0_u64,
                        outcome = "forbidden",
                        error_code = Some(-32001),
                        commit_sha = "",
                        path = "",
                        dry_run = dry_run_flag.unwrap_or(false),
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
                tracing::warn!(%request_id, tool = %tool_name, "no identity present — rejecting call");
                metrics::counter!(
                    "kbmcp_requests_total",
                    "outcome" => "unauthorized",
                )
                .increment(1);
                metrics::counter!(
                    "kbmcp_tool_calls_total",
                    "tool" => metric_tool,
                    "outcome" => "unauthorized",
                )
                .increment(1);
                tracing::info!(
                    %request_id,
                    %token_id,
                    %token_name,
                    %scopes_granted,
                    tool = %tool_name,
                    %args_sha,
                    duration_ms = 0_u64,
                    outcome = "unauthorized",
                    error_code = Some(-32000),
                    commit_sha = "",
                    path = "",
                    dry_run = dry_run_flag.unwrap_or(false),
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
        let duration_secs = start.elapsed().as_secs_f64();
        let duration_ms = (duration_secs * 1000.0) as u64;

        let (outcome, error_code) = match &result {
            Ok(CallToolResponse::Complete(r)) if r.is_error.unwrap_or(false) => {
                ("tool_error", None)
            }
            Ok(_) => ("success", None),
            Err(e) => match e.code.0 {
                -32002 => ("conflict", Some(e.code.0)),
                -32003 => ("policy_violation", Some(e.code.0)),
                _ => ("error", Some(e.code.0)),
            },
        };

        // Extract structured `data` fields off the error for richer audit
        // lines (commit_sha is only emitted from successful writes, not
        // errors — `path` is what the policy/conflict shapes carry).
        let (path_field, policy_category) = match &result {
            Err(e) => match &e.data {
                Some(d) => (
                    d.get("path").and_then(|v| v.as_str()).map(|s| s.to_owned()),
                    d.get("category")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_owned()),
                ),
                None => (None, None),
            },
            _ => (None, None),
        };

        // Metric increments. `kbmcp_request_duration_seconds` is the wall
        // clock for *every* call; `kbmcp_tool_calls_total` is per-tool with
        // outcome label; `kbmcp_requests_total` is the global outcome
        // counter; `kbmcp_write_conflicts_total` + `kbmcp_policy_hits_total`
        // fire only on the matching error kinds.
        metrics::histogram!(
            "kbmcp_request_duration_seconds",
            "tool" => metric_tool,
        )
        .record(duration_secs);
        metrics::counter!(
            "kbmcp_requests_total",
            "outcome" => outcome,
        )
        .increment(1);
        metrics::counter!(
            "kbmcp_tool_calls_total",
            "tool" => metric_tool,
            "outcome" => outcome,
        )
        .increment(1);
        if outcome == "conflict" {
            metrics::counter!(
                "kbmcp_write_conflicts_total",
                "tool" => metric_tool,
            )
            .increment(1);
        }
        if outcome == "policy_violation" {
            let cat = policy_category.as_deref().unwrap_or("unknown");
            metrics::counter!(
                "kbmcp_policy_hits_total",
                "category" => cat.to_owned(),
            )
            .increment(1);
        }

        // For successful writes, extract commit_sha + path from the structured
        // payload so the audit log has them on the same line.
        let (commit_sha, write_path) = match &result {
            Ok(CallToolResponse::Complete(r)) if !r.is_error.unwrap_or(false) => {
                extract_write_fields(r)
            }
            _ => (None, None),
        };

        // Update last-write tracking for kb_health. Limited to real mutating
        // tools — stubs return not_implemented without touching state, so
        // recording them would make `last_write_outcome` misleading.
        if WRITE_TOOLS.contains(&tool_name.as_str())
            && let Some(h) = &self.health
        {
            h.record_write(&tool_name, outcome);
        }

        tracing::info!(
            %request_id,
            %token_id,
            %token_name,
            %scopes_granted,
            tool = %tool_name,
            %args_sha,
            duration_ms,
            outcome,
            error_code,
            commit_sha = commit_sha.as_deref().unwrap_or(""),
            path = path_field.as_deref().or(write_path.as_deref()).unwrap_or(""),
            dry_run = dry_run_flag.unwrap_or(false),
            "tool call",
        );

        result
    }
}

/// Hash the JSON arguments with key-order normalization so identical payloads
/// across calls produce identical digests. Returns `""` for empty/missing
/// args. Used as `args_sha` in the audit log — operators can correlate
/// request lines without logging raw payloads.
fn compute_args_sha(args: Option<&rmcp::model::JsonObject>) -> String {
    let Some(map) = args else {
        return String::new();
    };
    if map.is_empty() {
        return String::new();
    }
    let mut hasher = sha2::Sha256::new();
    hash_object(&mut hasher, map);
    hex::encode(hasher.finalize())
}

/// Stream a canonical JSON encoding of `value` into `hasher` without
/// materializing the encoding as a `String`. Object keys are sorted; arrays
/// preserve order; primitives use `serde_json`'s standard encoding.
fn hash_canonical(hasher: &mut sha2::Sha256, value: &serde_json::Value) {
    use sha2::Digest;
    match value {
        serde_json::Value::Object(map) => hash_object(hasher, map),
        serde_json::Value::Array(arr) => {
            hasher.update(b"[");
            for (i, v) in arr.iter().enumerate() {
                if i > 0 {
                    hasher.update(b",");
                }
                hash_canonical(hasher, v);
            }
            hasher.update(b"]");
        }
        other => {
            // Primitive: rely on serde_json to produce stable scalar encoding.
            // Use `to_writer` to feed the hasher directly via a Write adapter.
            let _ = serde_json::to_writer(HasherWrite(hasher), other);
        }
    }
}

fn hash_object(hasher: &mut sha2::Sha256, map: &serde_json::Map<String, serde_json::Value>) {
    use sha2::Digest;
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort();
    hasher.update(b"{");
    for (i, k) in keys.into_iter().enumerate() {
        if i > 0 {
            hasher.update(b",");
        }
        let _ = serde_json::to_writer(HasherWrite(&mut *hasher), k);
        hasher.update(b":");
        hash_canonical(hasher, &map[k]);
    }
    hasher.update(b"}");
}

struct HasherWrite<'a>(&'a mut sha2::Sha256);

impl<'a> std::io::Write for HasherWrite<'a> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        use sha2::Digest;
        self.0.update(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Short ID for cross-correlating an audit-log line with downstream events.
/// 8 hex chars of getrandom; collision risk is irrelevant at the call rate.
fn generate_request_id() -> String {
    let mut bytes = [0u8; 4];
    if getrandom::fill(&mut bytes).is_err() {
        // Fall back to a process-local counter — never panic in the audit path.
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let v = COUNTER.fetch_add(1, Ordering::Relaxed);
        return format!("{v:08x}");
    }
    hex::encode(bytes)
}

/// Extract `commit_sha` and `path` from a successful write tool's structured
/// content (the `WriteResult` shape from sub-plan 06/07). Returns `(None,
/// None)` for read tools and any other shape.
fn extract_write_fields(result: &CallToolResult) -> (Option<String>, Option<String>) {
    let Some(structured) = &result.structured_content else {
        return (None, None);
    };
    let commit_sha = structured
        .get("commit_sha")
        .and_then(|v| v.as_str())
        .map(|s| s.to_owned());
    let path = structured
        .get("path")
        .and_then(|v| v.as_str())
        .map(|s| s.to_owned());
    (commit_sha, path)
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

    /// The instructions are a client's map of the surface; a tool missing from
    /// them is a tool the model will not reach for.
    #[test]
    fn instructions_name_every_tool() {
        let text = instructions();
        for tool in READ_TOOLS
            .iter()
            .chain(WRITE_TOOLS)
            .chain(ADMIN_TOOLS)
            .chain(stubs::STUB_TOOLS.iter().map(|(name, _)| name))
        {
            assert!(text.contains(tool), "instructions omit {tool}");
        }
    }
}
