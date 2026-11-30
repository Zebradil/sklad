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

## Tools

The tool list, with arguments, results and scopes, lives in
[tool-catalog.md](tool-catalog.md).

## Configuration

Layered via figment: built-in defaults → `kb-mcp.toml` → `KBMCP_*` env vars.

| Field        | Type           | Default           | Env var             |
|--------------|----------------|-------------------|---------------------|
| `listen`     | `SocketAddr`   | `127.0.0.1:8080`  | `KBMCP_LISTEN`      |
| `log_format` | `json\|pretty` | `pretty`          | `KBMCP_LOG_FORMAT`  |
| `journal_tz` | IANA TZ name   | `UTC`             | `KBMCP_JOURNAL_TZ`  |
| `inbox_kind` | kind name      | `inbox`           | `KBMCP_INBOX_KIND`  |
| `journal_kind` | kind name    | `journal`         | `KBMCP_JOURNAL_KIND` |

`inbox_kind` and `journal_kind` name the kinds `inbox_capture` and
`journal_append` write; the definition has no property that marks them.

Binding to `0.0.0.0` is rejected until sub-plan 09 (TLS/public exposure).
