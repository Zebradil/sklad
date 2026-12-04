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
SKLAD_AUTH_DB_PATH=/tmp/kb-auth.sqlite \
  ./target/debug/sklad token create --name laptop --scopes kb:read,kb:write

# 3. Run the server.
SKLAD_KB_PATH=/tmp/kb \
SKLAD_AUTH_DB_PATH=/tmp/kb-auth.sqlite \
SKLAD_OAUTH__ENABLED=false \
  ./target/debug/sklad serve
```

`sklad init` is idempotent; re-run it any time to repair a KB's structure.

The documentation lives at <https://zebradil.github.io/sklad/>: a
[getting-started tutorial](https://zebradil.github.io/sklad/getting-started/),
guides for deploying, authenticating clients, and operating the server, and
references for the CLI, configuration, and MCP tools.
