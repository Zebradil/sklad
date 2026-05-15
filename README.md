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
