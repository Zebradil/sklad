# Connecting clients

## Claude Code

```sh
claude mcp add --transport http kb-mcp \
  --header "Authorization=Bearer kbsk_a1b2c3d4_…" \
  http://127.0.0.1:8080/mcp
```

After registering, `claude mcp list` should show `kb-mcp ✓`. Tools appear as
`kb_search`, `tasks_create`, etc. inside Claude Code.

## mcp-cli

```sh
mcp-cli call \
  --transport http \
  --url http://127.0.0.1:8080/mcp \
  --header "Authorization: Bearer kbsk_a1b2c3d4_…" \
  --tool kb_search --params '{"query":"meeting notes","limit":10}'
```

`mcp-cli list-tools` enumerates the full surface.

## curl

The Streamable HTTP transport is plain JSON-RPC over POST. A typical
handshake looks like:

```sh
TOKEN="kbsk_a1b2c3d4_…"
BASE=http://127.0.0.1:8080/mcp

# 1. Initialize
INIT=$(curl -sS -X POST "$BASE" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{
    "protocolVersion":"2025-03-26",
    "capabilities":{},
    "clientInfo":{"name":"curl","version":"0"}
  }}' -D headers.txt)
SESSION=$(grep -i '^Mcp-Session-Id:' headers.txt | tr -d '\r' | cut -d' ' -f2)

# 2. List tools
curl -sS -X POST "$BASE" \
  -H "Authorization: Bearer $TOKEN" \
  -H "Mcp-Session-Id: $SESSION" \
  -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":2,"method":"tools/list"}'

# 3. Call kb_ping
curl -sS -X POST "$BASE" \
  -H "Authorization: Bearer $TOKEN" \
  -H "Mcp-Session-Id: $SESSION" \
  -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":3,"method":"tools/call",
       "params":{"name":"kb_ping"}}'
```

## Claude.ai Custom Connector

> See `plans/09-deploy-and-oauth.md`. Custom Connectors require a public
> TLS endpoint (Caddy in front of `kb-mcp`) and OAuth 2.1; sub-plan 09
> documents the full setup.
