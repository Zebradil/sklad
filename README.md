# kb-mcp

Single-user remote Model Context Protocol (MCP) server in Rust that exposes a
markdown + YAML-frontmatter knowledge base (Obsidian-edited, git-backed) to
MCP-aware LLM clients. Markdown stays the source of truth; reads go through a
SQLite/FTS5 index, writes go through atomic-write + git-commit with optimistic
concurrency.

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
cargo build -p kbmcp-server --bins        # builds kbmcp-server + kb-mcp

# 1. Initialize the KB project dir (git repo + required dirs + .gitignore).
#    The server refuses to boot against an uninitialized directory.
./target/debug/kb-mcp init --path /tmp/kb

# 2. Mint a bearer token.
KBMCP_AUTH_DB_PATH=/tmp/kb-auth.sqlite \
  ./target/debug/kb-mcp token create --name laptop --scopes kb:read,kb:write

# 3. Run the server.
KBMCP_KB_PATH=/tmp/kb \
KBMCP_AUTH_DB_PATH=/tmp/kb-auth.sqlite \
KBMCP_OAUTH__ENABLED=false \
  ./target/debug/kbmcp-server
```

`kb-mcp init` is idempotent; re-run it any time to repair a KB's structure. See
[`docs/operations.md`](./docs/operations.md) for the deploy runbook, and
[`docs/web.md`](./docs/web.md) for the optional read-only browser view and
single-page share links (off by default).
