# Architecture

`sklad` is a single-binary CLI, web UI, and MCP (Model Context Protocol) server
that exposes a personal Markdown knowledge base — entities, journal pages,
tasks — as structured tools an LLM can read and (with `kb:write` scope) edit.
The server talks to a single `git` working tree on disk, builds an in-memory
index for fast queries, and commits every mutation.

```
                ┌────────────────────────────┐
                │  MCP client (Claude Code,  │
                │  mcp-cli, custom)          │
                └─────────────┬──────────────┘
                              │  HTTP /mcp  (Streamable HTTP, 2025-03-26)
                              ▼
                ┌────────────────────────────┐
                │  axum router               │
                │  /healthz /readyz /mcp     │
                │  (+ / /<path> /s/<id> when │
                │   the web surface is on)   │
                └─────────────┬──────────────┘
                              │
                ┌─────────────▼──────────────┐
                │  AuthLayer (Bearer kbsk_…) │  ──► sqlite: state/auth.sqlite
                └─────────────┬──────────────┘
                              │  TokenIdentity injected
                ┌─────────────▼──────────────┐
                │  rmcp StreamableHttpService│
                │   + KbMcpHandler           │
                │   (scope check + audit log)│
                └──────┬──────────────┬──────┘
                       │              │
                       ▼              ▼
               ┌──────────────┐  ┌──────────────────┐
               │ Read tools   │  │ Write tools      │
               │ index queries│  │ WritePipeline    │
               └──────┬───────┘  └────────┬─────────┘
                      │                   │
                      ▼                   ▼
              ┌──────────────────────────────────┐
              │  storage layer                   │
              │  ├─ Kb (definition + in-memory   │
              │  │  index, rebuilt and swapped)  │
              │  ├─ Root (FS adapter)            │
              │  ├─ Repo (git2)                  │
              │  └─ Watcher (notify, 250ms       │
              │     debounce, full rebuild)      │
              └─────────────┬────────────────────┘
                            ▼
                    /data/know (git working tree)
                    /data/state (sqlite + locks)
```

## Crate layout

- `crates/core`, `crates/framework`, `crates/retrieval` — the markdown dialect, the `.kb/framework.toml` definition (kinds, tasks, templates), and the in-memory index.
- `crates/domain` — `Frontmatter` parsing.
- `crates/auth` — token storage (sqlite), bearer parsing, scope model, share-link registry.
- `crates/storage` — filesystem adapter, the `Kb` snapshot (definition + index), git wrapper, notify watcher, write pipeline.
- `crates/tools` — MCP tool surface (read tools, write tools, `kb_health`).
- `crates/server` — server library, axum router builder, config, auth tower layer, Prometheus metrics, health endpoints, read-only HTML surface (`web`, see [web.md](./web.md)).
- `crates/cli` — the `sklad` binary combining local CLI commands and server admin commands.

## Request lifecycle

1. Client sends `POST /mcp` with `Authorization: Bearer kbsk_…`.
2. `AuthLayer` looks up the token in `state/auth.sqlite`, verifies its
   Argon2id hash, and injects `TokenIdentity` (token id + scopes) into
   request extensions.
3. `rmcp` dispatches to `KbMcpHandler::call_tool`, which:
   - looks up the required scope for the tool name
   - rejects insufficient scopes with `-32001`
   - hashes the JSON args (`args_sha`) for audit correlation
   - dispatches to the tool
   - emits a structured audit log line with the canonical field set
     (see `docs/operations.md`)
   - increments Prometheus counters and the request-duration histogram.
4. For writes, the tool builds a `WriteRequest` and hands it to
   `WritePipeline::execute`, which holds a per-file `fs2` flock, runs the
   policy scan on changed lines, writes atomically (tmpfile + rename), and
   commits to git. The watcher reconciles the index a few hundred ms later.

## Observability surface

- **Audit log**: every tool call emits one JSON line (when `log_format=json`).
- **Prometheus metrics**: separate listener on `127.0.0.1:9090` (default).
- **Liveness/readiness**: `/healthz`, `/readyz` on the main listener.
- **`kb_health`** admin tool: same data the operator sees, exposed to the LLM.
