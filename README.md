# sklad

Single-user Markdown + YAML-frontmatter knowledge base engine in Rust: local
CLI, optional read-only web UI with single-page share links, and a remote
Model Context Protocol (MCP) server over Streamable HTTP.

Markdown + git stay the source of truth; the KB's `.kb/framework.toml` defines
its kinds, fields, checks, and task syntax. Reads go through an in-memory index
rebuilt on change, and writes go through atomic-write + git-commit with
optimistic concurrency.

## Build

```sh
cargo build --workspace
cargo test --workspace
```

The stable Rust toolchain is selected automatically via `rust-toolchain.toml`.

## Quickstart (local)

```sh
cargo build -p sklad-cli                  # builds sklad

# 1. Initialize the KB project dir (git repo + .gitignore) and give it a
#    definition. The server refuses to boot without either.
./target/debug/sklad init --path /tmp/kb
mkdir -p /tmp/kb/.kb && echo 'version = 1' > /tmp/kb/.kb/framework.toml

# 2. Mint a bearer token.
KBMCP_AUTH_DB_PATH=/tmp/kb-auth.sqlite \
  ./target/debug/sklad token create --name laptop --scopes kb:read,kb:write

# 3. Run the server.
KBMCP_KB_PATH=/tmp/kb \
KBMCP_AUTH_DB_PATH=/tmp/kb-auth.sqlite \
KBMCP_OAUTH__ENABLED=false \
  ./target/debug/sklad serve
```

`sklad init` is idempotent; re-run it any time to repair a KB's structure. See
[`docs/architecture.md`](./docs/architecture.md) for the system map,
[`docs/operations.md`](./docs/operations.md) for the deploy runbook, and
[`docs/web.md`](./docs/web.md) for the optional read-only browser view and
single-page share links (off by default).
