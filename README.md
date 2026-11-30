# kb-mcp

Single-user remote Model Context Protocol (MCP) server in Rust that exposes a
markdown + YAML-frontmatter knowledge base (git-backed) to MCP-aware LLM
clients. Markdown stays the source of truth; the KB's `.kb/framework.toml`
defines its kinds, fields and task syntax, reads go through an in-memory index
rebuilt on change, and writes go through atomic-write + git-commit with
optimistic concurrency.

The original design doc is [`mcp-knowledge-base.md`](./mcp-knowledge-base.md).
The executable build is split into sub-plans under [`plans/`](./plans/), starting
with [`plans/00-starter.md`](./plans/00-starter.md).

## Build

```sh
cargo build --workspace
cargo test --workspace
```

The stable Rust toolchain is selected automatically via `rust-toolchain.toml`.

## Quickstart (local)

```sh
cargo build -p kbmcp-cli                  # builds kb

# 1. Initialize the KB project dir (git repo + .gitignore) and give it a
#    definition. The server refuses to boot without either.
./target/debug/kb init --path /tmp/kb
mkdir -p /tmp/kb/.kb && echo 'version = 1' > /tmp/kb/.kb/framework.toml

# 2. Mint a bearer token.
KBMCP_AUTH_DB_PATH=/tmp/kb-auth.sqlite \
  ./target/debug/kb token create --name laptop --scopes kb:read,kb:write

# 3. Run the server.
KBMCP_KB_PATH=/tmp/kb \
KBMCP_AUTH_DB_PATH=/tmp/kb-auth.sqlite \
KBMCP_OAUTH__ENABLED=false \
  ./target/debug/kb serve
```

`kb init` is idempotent; re-run it any time to repair a KB's structure. See
[`docs/operations.md`](./docs/operations.md) for the deploy runbook, and
[`docs/web.md`](./docs/web.md) for the optional read-only browser view and
single-page share links (off by default).
