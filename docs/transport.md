# MCP Transport

## Decision: rmcp SDK

We use the official Rust MCP SDK ([rmcp](https://crates.io/crates/rmcp) v1.x) for
Streamable HTTP transport. The rmcp spike proved that `StreamableHttpService`
integrates cleanly with axum and handles the full MCP lifecycle out of the box:

- Session management (`Mcp-Session-Id` header, `LocalSessionManager`)
- JSON-RPC 2.0 dispatch (initialize, tools/list, tools/call, ping, shutdown)
- SSE response streaming per the MCP Streamable HTTP spec (2025-03-26)
- Standard error codes (-32601 Method not found, -32602 Invalid params, etc.)

A custom JSON-RPC handler was **not** needed.

### Feature flags

```toml
rmcp = { version = "1", features = ["server", "macros", "transport-streamable-http-server"] }
```

## Adding a new tool

1. Add a method to `KbMcpHandler` in `crates/tools/src/lib.rs` annotated with
   `#[rmcp::tool(name = "kb.your_tool", description = "...")]`.
2. For tools with parameters, define a struct deriving `Deserialize` + `JsonSchema`
   and accept `Parameters<YourStruct>`.
3. Return `Result<CallToolResult, ErrorData>`.
4. The tool is automatically registered by the `#[tool_router]` macro — no manual
   registry wiring needed.

### Example

```rust
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct SearchArgs {
    pub query: String,
}

#[rmcp::tool(name = "kb_search", description = "Search the knowledge base")]
async fn kb_search(
    &self,
    Parameters(args): Parameters<SearchArgs>,
) -> Result<CallToolResult, ErrorData> {
    // ...
}
```

## Routes

| Method | Path       | Purpose                              |
|--------|------------|--------------------------------------|
| POST   | `/mcp`     | MCP JSON-RPC over Streamable HTTP    |
| GET    | `/mcp`     | SSE stream-back (handled by rmcp)    |
| GET    | `/healthz` | Health check (returns 200 OK)        |

## Tool catalog (v1)

All read tools require the `kb:read` scope. Write/admin tools land in sub-plan 06+.

| Tool                | Args                                            | Returns                  | Notes                                                            |
|---------------------|-------------------------------------------------|--------------------------|------------------------------------------------------------------|
| `kb_ping`           | —                                               | `{ ok, server_version, server_time }` | Health check; bypasses no logic but still scope-gated. Result includes both `structuredContent` and a text-encoded JSON copy in `content[0]`. |
| `kb_search`         | `{ query, kinds?, tags?, status?, limit?, cursor? }` | `Page<SearchHit>`   | FTS5 over entities + tasks. `cursor` is accepted but ignored (rankings shift between calls, so continuation tokens aren't meaningful); the response always omits `next_cursor`. |
| `kb_list`           | `{ kind, status?, tags?, since?, limit?, cursor? }` | `Page<EntitySummary>` | Notes in a project or area folder, other than `index.md`, are `page`. |
| `kb_get`            | `{ path }` OR `{ kind, slug }`                  | `EntityView \| null`     | Returns `blob_sha` for optimistic concurrency in write tools.    |
| `tasks_list_due`    | `{ scope, limit?, include_done?, cursor? }`     | `Page<TaskView>`         | `scope` is an internally-tagged object keyed by `kind`: `{"kind":"today"}`, `{"kind":"overdue"}`, `{"kind":"upcoming","days":7}` (days optional, default 7, range 1–365), or `{"kind":"range","from":"YYYY-MM-DD","to":"YYYY-MM-DD"}`. "Today" is UTC. `cursor` is reserved/unsupported — passing one returns `-32602`. |
| `journal_get_today` | `{ date? }`                                     | `EntityView \| null`     | Read-only; defaults to today in configured `journal_tz`. Creation lives in sub-plan 07. |
| `people_get`        | `{ slug }` OR `{ name }` (exactly one)          | `EntityView \| null`     | Fuzzy name match via trigram-Dice (threshold 0.55); biases toward null over wrong match. |
| `inbox_list`        | `{ limit?, since?, cursor? }`                   | `Page<EntitySummary>`    | Ordered by `captured` desc.                                      |

Cursors are opaque strings keyed to the kind + sort order. Reusing a cursor with a different filter set is undefined; clients should treat cursors as one-shot continuation tokens.

## Configuration

Layered via figment: built-in defaults → `kb-mcp.toml` → `KBMCP_*` env vars.

| Field        | Type           | Default           | Env var             |
|--------------|----------------|-------------------|---------------------|
| `listen`     | `SocketAddr`   | `127.0.0.1:8080`  | `KBMCP_LISTEN`      |
| `log_format` | `json\|pretty` | `pretty`          | `KBMCP_LOG_FORMAT`  |
| `journal_tz` | IANA TZ name   | `UTC`             | `KBMCP_JOURNAL_TZ`  |

Binding to `0.0.0.0` is rejected until sub-plan 09 (TLS/public exposure).
