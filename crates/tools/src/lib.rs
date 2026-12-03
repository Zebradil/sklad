mod date;
mod error;
mod ping;
mod schema;
mod views;

pub mod archive;
pub mod inbox;
pub mod journal;
pub mod kb;
pub mod share;
pub mod write;

use std::sync::Arc;

use rmcp::ErrorData;
use sha2::Digest;
use sklad_auth::{Scope, TokenIdentity};
use sklad_storage::fs::Root;
use sklad_storage::kb::Kb;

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

/// Tools that need `kb:read`.
pub const READ_TOOLS: &[&str] = &[
    "kb_ping",
    "kb_search",
    "kb_read",
    "kb_grep",
    "kb_list",
    "kb_kinds",
    "kb_next",
    "kb_backlinks",
    "kb_related",
    "kb_git_log",
];

/// Tools that need `kb:write`.
pub const WRITE_TOOLS: &[&str] = &[
    "kb_create",
    "kb_edit",
    "inbox_capture",
    "journal_append",
    "share_create",
    "share_list",
    "share_revoke",
];

/// Tools that need `kb:admin`.
pub const ADMIN_TOOLS: &[&str] = &["kb_health", "archive_move", "archive_restore"];

/// The scope a tool needs. An unknown name needs `kb:read`; the router
/// rejects it after the scope check.
fn required_scope(tool_name: &str) -> Scope {
    if ADMIN_TOOLS.contains(&tool_name) {
        Scope::KbAdmin
    } else if WRITE_TOOLS.contains(&tool_name) {
        Scope::KbWrite
    } else {
        Scope::KbRead
    }
}

/// Bounded label value for the `tool` Prometheus label. User-supplied tool
/// names that don't match any registered tool collapse to `"unknown"` so a
/// misbehaving client cannot mint unbounded label cardinality.
fn metric_tool_label(tool_name: &str) -> &'static str {
    READ_TOOLS
        .iter()
        .chain(WRITE_TOOLS)
        .chain(ADMIN_TOOLS)
        .find(|n| **n == tool_name)
        .copied()
        .unwrap_or("unknown")
}

/// Server instructions: the tool surface, assembled from the tool-name
/// constants so a tool added to one of them can never go unadvertised, then
/// the KB's conventions (plan 12 §5).
fn instructions(conventions: &str) -> String {
    format!(
        "Knowledge-base MCP server over a git-backed Markdown KB. The conventions \
         below say what goes where.\n\
         \n\
         Read (scope kb:read): {read}.\n\
         Write (scope kb:write): {write}.\n\
         Admin (scope kb:admin): {admin}.\n\
         \n\
         Finding: `kb_search` ranks sections by stemmed, typo-tolerant terms; each hit \
         names its `heading` and `lines`. `kb_grep` matches a regex line by line. \
         `kb_read` returns a file or one section (anchor or heading trail) with its \
         `blob_sha`. `kb_next` lists active work items, then open tasks by date.\n\
         \n\
         Writing: `kb_create` makes a file of a kind (or a standalone template) at the \
         path the definition gives; pass `body` to fill it in the same commit. `kb_edit` \
         changes an existing file with `str_replace` edits, each `old_str` matching \
         exactly once; pass the `blob_sha` from `kb_read` as `expected_sha`. Both return \
         `violations` from the KB's checks for the result: fix errors with `kb_edit`. \
         Every write is one git commit; `dry_run: true` returns the diff instead.\n\
         \n\
         Where writes land: the server's own git clone. A write's `commit_sha` confirms \
         the commit there. `pushed: true` means it reached the git remote; \
         `pushed: false` means it has not yet, so other checkouts cannot see it: tell \
         the user. No `pushed` field means the server does not sync.\n\
         \n\
         {conventions}",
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
    kb: Arc<Kb>,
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
    pub fn new(server_version: String, root: Arc<Root>, kb: Arc<Kb>, journal_tz: String) -> Self {
        Self {
            server_version,
            kb,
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
        kb: Arc<Kb>,
        write_ctx: WriteCtx,
        health: Option<Arc<HealthState>>,
    ) -> Self {
        let journal_tz = write_ctx.journal_tz.clone();
        Self {
            server_version,
            kb,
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

    // --- read tools -------------------------------------------------------

    #[rmcp::tool(
        name = "kb_search",
        description = "Ranked full-text search over sections of every note. Each hit has path, heading, lines and a snippet."
    )]
    async fn kb_search(
        &self,
        Parameters(args): Parameters<kb::search::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        kb::search::run(&self.kb, args).await
    }

    #[rmcp::tool(
        name = "kb_read",
        description = "Read a file, or one section of it by anchor or heading trail. Returns content, line range and the file's blob_sha for kb_edit."
    )]
    async fn kb_read(
        &self,
        Parameters(args): Parameters<kb::read::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        kb::read::run(&self.kb, &self.root, args).await
    }

    #[rmcp::tool(
        name = "kb_grep",
        description = "Regex over the lines of markdown files, optionally limited by path globs. Returns path, line and text, with optional context lines."
    )]
    async fn kb_grep(
        &self,
        Parameters(args): Parameters<kb::grep::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        kb::grep::run(&self.kb, args).await
    }

    #[rmcp::tool(
        name = "kb_list",
        description = "List the units of one kind, filtered by state, tags or modification date. Returns Page<EntitySummary>."
    )]
    async fn kb_list(
        &self,
        Parameters(args): Parameters<kb::list::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        kb::list::run(&self.kb, args).await
    }

    #[rmcp::tool(
        name = "kb_kinds",
        description = "List the kinds the KB's definition names, with labels and descriptions."
    )]
    async fn kb_kinds(&self) -> Result<CallToolResult, ErrorData> {
        kb::kinds::run(&self.kb).await
    }

    #[rmcp::tool(
        name = "kb_next",
        description = "What to work on: active work items with their next action, then open tasks in date buckets (overdue, today, in-progress, upcoming, priority)."
    )]
    async fn kb_next(
        &self,
        Parameters(args): Parameters<kb::next::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        kb::next::run(&self.kb, &self.journal_tz, args).await
    }

    #[rmcp::tool(
        name = "kb_backlinks",
        description = "Find notes whose links resolve to a target, in any link style, with line and heading."
    )]
    async fn kb_backlinks(
        &self,
        Parameters(args): Parameters<kb::backlinks::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        kb::backlinks::run(&self.kb, args).await
    }

    #[rmcp::tool(
        name = "kb_related",
        description = "Find notes related to a source note: linked within two hops, or sharing tags."
    )]
    async fn kb_related(
        &self,
        Parameters(args): Parameters<kb::related::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        kb::related::run(&self.kb, args).await
    }

    #[rmcp::tool(
        name = "kb_git_log",
        description = "Recent commit history of the KB repo, optionally filtered to a path."
    )]
    async fn kb_git_log(
        &self,
        Parameters(args): Parameters<kb::git_log::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        kb::git_log::run(&self.kb, &self.root, args).await
    }

    // --- write tools ------------------------------------------------------

    #[rmcp::tool(
        name = "kb_create",
        description = "Create a unit of a kind (or a standalone template) from its template, at the path the definition gives, as one commit. Optional body, frontmatter fields and path placeholders."
    )]
    async fn kb_create(
        &self,
        Parameters(args): Parameters<kb::create::Args>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let id = identity_or_anonymous(extract_identity(&context));
        kb::create::run(self.write_ctx()?, id, args).await
    }

    #[rmcp::tool(
        name = "kb_edit",
        description = "Edit one existing file with ordered str_replace edits (each old_str must match exactly once), as one commit. expected_sha guards against concurrent changes; dry_run returns the diff. Returns check violations for the result."
    )]
    async fn kb_edit(
        &self,
        Parameters(args): Parameters<kb::edit::Args>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let id = identity_or_anonymous(extract_identity(&context));
        kb::edit::run(self.write_ctx()?, id, args).await
    }

    #[rmcp::tool(
        name = "inbox_capture",
        description = "Capture a note into the inbox in one call: a new inbox unit from its template, with the body below it."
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
        name = "journal_append",
        description = "Append a paragraph (or a heading and body) to a day's journal entry, creating the entry from its template in the same commit when it does not exist. Passing expected_sha for a day without an entry returns a conflict."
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
        name = "share_create",
        description = "Mint a share link for one KB page. Returns the URL to send. Writes a registry row only — no commit."
    )]
    async fn share_create(
        &self,
        Parameters(args): Parameters<share::create::Args>,
    ) -> Result<CallToolResult, ErrorData> {
        share::create::run(self.share_ctx()?, &self.kb, &self.root, args).await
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
        kb::health::run(&self.kb, health).await
    }

    #[rmcp::tool(
        name = "archive_move",
        description = "Move a file under the archive prefix. Destructive; requires confirm=true."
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
        description = "Restore a file from the archive back to its original path."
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

impl KbMcpHandler {
    /// The KB's conventions for remote agents (plan 12 §5): structure,
    /// fields, states and task syntax from the definition, plus the
    /// `AGENTS.md` sections it names.
    fn conventions(&self) -> String {
        let s = self.kb.snapshot();
        let agents = s.framework.agents_file().and_then(|path| s.doc(path));
        s.framework.mcp_instructions(agents)
    }

    /// Every tool with self-contained schemas, and the `kind` argument of
    /// `kb_list` and `kb_create` limited to what the definition names.
    fn advertised_tools(&self) -> Vec<Tool> {
        let s = self.kb.snapshot();
        let kinds: Vec<serde_json::Value> = s
            .framework
            .kinds()
            .iter()
            .map(|k| k.name.clone().into())
            .collect();
        let mut creatable = kinds.clone();
        creatable.extend(
            s.framework
                .standalone_templates()
                .iter()
                .map(|t| t.name.clone().into()),
        );
        self.tool_router
            .list_all()
            .into_iter()
            .map(|mut tool| {
                let mut input = schema::inline_defs(&tool.input_schema);
                let allowed = match tool.name.as_ref() {
                    "kb_list" => Some(&kinds),
                    "kb_create" => Some(&creatable),
                    _ => None,
                };
                if let Some(allowed) = allowed
                    && let Some(kind) = input
                        .get_mut("properties")
                        .and_then(|p| p.get_mut("kind"))
                        .and_then(|k| k.as_object_mut())
                {
                    kind.insert("enum".to_owned(), allowed.clone().into());
                }
                tool.input_schema = Arc::new(input);
                if let Some(out) = tool.output_schema.as_ref() {
                    tool.output_schema = Some(Arc::new(schema::inline_defs(out)));
                }
                tool
            })
            .collect()
    }
}

#[tool_handler]
impl ServerHandler for KbMcpHandler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("kb-mcp", &self.server_version))
            .with_protocol_version(ProtocolVersion::V_2025_03_26)
            .with_instructions(instructions(&self.conventions()))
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
        let tools = self.advertised_tools();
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

        // Last-write tracking for kb_health.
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

    fn test_handler() -> (tempfile::TempDir, KbMcpHandler) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".kb/templates")).unwrap();
        std::fs::write(dir.path().join(".kb/templates/memo.md"), "# {{title}}\n").unwrap();
        std::fs::write(
            dir.path().join(".kb/framework.toml"),
            "version = 1\n[kinds.note]\nlabel = \"Notes\"\ndescription = \"A note.\"\nfile = \"notes/{slug}.md\"\n[templates.memo]\n",
        )
        .unwrap();
        let root = Arc::new(Root::new(dir.path().to_path_buf()).unwrap());
        let kb = Arc::new(Kb::load(dir.path()).unwrap());
        let handler = KbMcpHandler::new("0.0.1-test".into(), root, kb, "UTC".into());
        (dir, handler)
    }

    #[test]
    fn version_is_non_empty() {
        assert!(!version().is_empty());
    }

    #[test]
    fn handler_has_correct_server_info() {
        let (_dir, handler) = test_handler();
        let info = handler.get_info();
        assert_eq!(info.server_info.name, "kb-mcp");
        // The definition's conventions follow the tool-surface text.
        assert!(info.instructions.unwrap().contains("Notes"));
    }

    /// `kind` enums are filled from the definition, inline.
    #[test]
    fn kind_enums_come_from_the_definition() {
        let (_dir, handler) = test_handler();
        let tools = handler.advertised_tools();
        for (name, want) in [
            ("kb_list", serde_json::json!(["note"])),
            ("kb_create", serde_json::json!(["note", "memo"])),
        ] {
            let tool = tools.iter().find(|t| t.name == name).unwrap();
            let kind = &tool.input_schema["properties"]["kind"];
            assert_eq!(kind["type"], "string", "{name}");
            assert_eq!(kind["enum"], want, "{name}");
        }
        assert!(tools.iter().all(|t| !t.input_schema.contains_key("$defs")));
    }

    /// Every registered tool has exactly one scope list, and every listed
    /// name is registered.
    #[test]
    fn scope_lists_match_the_router() {
        let (_dir, handler) = test_handler();
        let mut listed: Vec<&str> = READ_TOOLS
            .iter()
            .chain(WRITE_TOOLS)
            .chain(ADMIN_TOOLS)
            .copied()
            .collect();
        listed.sort_unstable();
        let mut registered: Vec<String> = handler
            .tool_router
            .list_all()
            .into_iter()
            .map(|t| t.name.to_string())
            .collect();
        registered.sort_unstable();
        assert_eq!(listed, registered);
        assert_eq!(required_scope("kb_edit"), Scope::KbWrite);
        assert_eq!(required_scope("kb_grep"), Scope::KbRead);
        assert_eq!(required_scope("archive_move"), Scope::KbAdmin);
    }

    /// The instructions are a client's map of the surface; a tool missing from
    /// them is a tool the model will not reach for.
    #[test]
    fn instructions_name_every_tool() {
        let text = instructions("");
        for tool in READ_TOOLS.iter().chain(WRITE_TOOLS).chain(ADMIN_TOOLS) {
            assert!(text.contains(tool), "instructions omit {tool}");
        }
    }

    /// The fixture carries the reference definition (plan 12 §1.5). Every
    /// byte of the instructions is context a client pays for on each session.
    #[test]
    fn instructions_stay_short_on_the_reference_definition() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../server/tests/fixtures/know-mini");
        let root = Arc::new(Root::new(dir.clone()).unwrap());
        let kb = Arc::new(Kb::load(&dir).unwrap());
        let handler = KbMcpHandler::new("0.0.1-test".into(), root, kb, "UTC".into());
        let text = handler.get_info().instructions.unwrap();
        eprintln!("instructions: {} bytes\n{text}", text.len());
        assert!(text.len() < 6 * 1024, "{} bytes", text.len());
        assert!(!text.contains("sklad new") && !text.contains("sklad check"));
        // The framework names MCP tools in the conventions; they must exist.
        let re = regex::Regex::new(r"`([a-z]+_[a-z_]+)`").unwrap();
        for name in re.captures_iter(&text).map(|c| c[1].to_owned()) {
            if name.starts_with("kb_") {
                assert!(
                    metric_tool_label(&name) != "unknown",
                    "{name} is not a tool"
                );
            }
        }
    }
}
