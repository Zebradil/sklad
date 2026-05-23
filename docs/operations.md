# Operations

## Logs

`kb-mcp` writes one structured tracing event per tool call at INFO. With
`log_format=json` each line is a JSON object. Canonical field set:

| Field           | Type    | Notes                                                                 |
|-----------------|---------|-----------------------------------------------------------------------|
| `ts`            | string  | RFC3339, emitted by tracing's JSON formatter.                         |
| `request_id`    | string  | 8 hex chars, random per call — use to correlate related lines.        |
| `token_id`      | string  | 8-char id from the bearer token. `anonymous` if no token.             |
| `token_name`    | string  | Human label from token creation.                                      |
| `scopes_granted`| string  | Space-separated scopes (e.g. `"kb:read kb:write"`).                   |
| `tool`          | string  | Full tool name, e.g. `tasks.create`.                                  |
| `args_sha`      | string  | SHA-256 of canonical-JSON args (sorted keys). Empty if no args.       |
| `duration_ms`   | u64     | Wall-clock from dispatch to result.                                   |
| `outcome`       | string  | `success`, `tool_error`, `conflict`, `policy_violation`, `error`, `forbidden`, `unauthorized`. |
| `error_code`    | i64?    | JSON-RPC error code, set only when the dispatcher returns an `Err` (outcomes `conflict`, `policy_violation`, `error`, `forbidden`, `unauthorized`). `null` for `success` and `tool_error` (the latter carries an in-band `is_error` payload rather than a JSON-RPC error). |
| `commit_sha`    | string  | git commit oid for successful writes (empty otherwise).               |
| `path`          | string  | Affected KB-relative path for writes (empty for reads).               |
| `dry_run`       | bool    | `true` if the caller passed `dry_run: true`.                          |

The full request body is **not** logged at INFO. To inspect it, raise the
filter to TRACE for the offending tool (`RUST_LOG=kbmcp_tools=trace`).
`args_sha` lets you correlate without re-emitting payloads.

### Grepping

```sh
# All conflicts in the last hour
journalctl -u kb-mcp --since '1 hour ago' | jq 'select(.outcome=="conflict")'

# All calls from a specific token
journalctl -u kb-mcp | jq 'select(.token_id=="a1b2c3d4")'

# Slow tools (p99-ish, ad-hoc)
journalctl -u kb-mcp | jq 'select(.duration_ms>1000) | {tool,duration_ms}'
```

## Metrics

Prometheus exposition on a separate localhost-only listener — default
`127.0.0.1:9090`. The main `/mcp` listener is unaffected.

Recommended alerts:

- `kbmcp_requests_total{outcome="error"}` rate > 1/min for 5 min.
- `kbmcp_write_conflicts_total` rate > 1/min for 5 min (indicates an
  off-server editor competing with the LLM).
- `kbmcp_policy_hits_total` rate > 0 — every block deserves a look.
- `histogram_quantile(0.99, kbmcp_request_duration_seconds_bucket)` > 1s.
- `kbmcp_watcher_events_total` flat for >1h while writes occur (watcher
  silent — restart).

Available metrics (label sets in parentheses):

- `kbmcp_requests_total{outcome}` — counter, every dispatched call.
- `kbmcp_request_duration_seconds{tool}` — histogram, buckets 1ms…10s.
- `kbmcp_tool_calls_total{tool,outcome}` — counter, per-tool.
- `kbmcp_write_conflicts_total{tool}` — counter.
- `kbmcp_policy_hits_total{category}` — counter (categories: `secret`,
  `email_address`, `phone_number`, `physical_address`; `unknown`
  indicates a policy_violation that propagated without a category field —
  investigate as a regression).
- `kbmcp_index_entities` — gauge, sampled every 30s.
- `kbmcp_index_tasks` — gauge, sampled every 30s.
- `kbmcp_watcher_events_total{kind}` — counter (kinds: `changed`,
  `removed`, `directory_removed`, `directory_changed`).
- `kbmcp_git_repo_size_bytes` — gauge, sampled hourly.

User-supplied values (paths, slugs) are **never** label values — only
bounded enums (`tool`, `outcome`, `kind`, `category`).

## Backups

Two files matter:

- `state/auth.sqlite` — token DB. Small, copy nightly.
  Lost: regenerate tokens via the CLI; clients re-pair.
- `state/index.sqlite` — search index. **Disposable.** On loss, delete it
  and restart; the server reindexes from the KB git tree on boot.

The KB itself (`/data/know`) is a git working tree — push it to a remote
for off-site backup. The deploy compose file does not auto-push; sub-plan
09 adds an optional post-commit push hook.

## Common failures

### "stale index"

Symptom: `kb.search` doesn't find a file you just edited outside the
server. Cause: watcher debounce (250 ms) or watcher silent.

Fix: bounce the server, or wait — the watcher reconciles within
~250 ms of `fs::flush`. Persistent staleness implies the watcher thread
died; restart the server.

### "git unpushed"

Symptom: `kb.health` shows `kb_repo_dirty: true` /
`kb_repo_unpushed_commits > 0`.

Fix: `cd /data/know && git push`. The server doesn't push automatically.

### "watcher silent"

Symptom: file changes don't appear in `kb.search` even after several
seconds. Cause: watcher thread crashed (rare; logs as `error="watcher
channel closed"`).

Fix: restart the server.

### "token revoked"

Symptom: client gets HTTP 401 with `WWW-Authenticate: Bearer`.

Fix: issue a fresh token via `kb-mcp token create` and update the client.

## Audit-log verification

The schema above is the contract. After any code change that touches
`crates/tools/src/lib.rs::call_tool` or the write pipeline's tracing
output, re-verify the fields against this doc.
