# Tool catalog

This is the canonical list of MCP tools exposed by `kb-mcp`. An integration
test (`crates/server/tests/tool_catalog.rs`) fails CI if any registered tool
is missing an entry below.

## Read tools (scope: `kb:read`)

### `kb.ping`
- **Description**: Health-check — returns server version and current time.
- **Args**: none
- **Returns**: `{ ok, server_version, server_time }` as JSON text.
- **Errors**: none.

### `kb.search`
- **Description**: Full-text search over entities and tasks (FTS5).
- **Args**: `{ query: string, kinds?: string[], status?: string, tags?: string[], limit?: number, cursor?: string }` (cursor is reserved; not yet honored)
- **Returns**: `Vec<SearchHit>` with `{path, kind, slug, snippet, rank, blob_sha}`.
- **Errors**: `-32602` invalid args; `-32603` internal.

### `kb.list`
- **Description**: List entities of a given kind. Pagination via opaque cursors. The aliases `project`/`area` expand to include their `_dir` form.
- **Args**: `{ kind: Kind, status?: string, tags?: string[], since?: string (YYYY-MM-DD), limit?: number, cursor?: string }` — `kind` is a schema enum; call `kb.kinds` for the values.
- **Returns**: `Page<EntitySummary>` — `{ items, next_cursor? }`.
- **Errors**: `-32602` invalid args (incl. malformed cursor / unknown kind); `-32603` internal.

### `kb.kinds`
- **Description**: Enumerate every entity kind accepted by `kb.list` / `kb.search`, with descriptions and alias expansion. No args.
- **Args**: `{}`
- **Returns**: `{ kinds: { name: string, description: string, expands_to: string[] }[] }`.
- **Errors**: `-32603` internal.

### `kb.get`
- **Description**: Fetch an entity by path OR `{kind, slug}`. Returns `null` if missing.
- **Args**: `{ path: string } | { kind: string, slug: string }`
- **Returns**: `EntityView` with `frontmatter`, `body`, `structured`, `blob_sha`, `mtime`.
- **Errors**: `-32602` invalid args; `-32603` internal.

### `tasks.list_due`
- **Description**: List tasks by due-date scope.
- **Args**: `{ scope: { kind: "today" } | { kind: "overdue" } | { kind: "upcoming", days?: number } | { kind: "range", from: string, to: string }, limit?: number, cursor?: string, include_done?: bool }`
- **Returns**: `Vec<TaskView>`.
- **Errors**: `-32602` invalid args; `-32603` internal.

### `journal.get_today`
- **Description**: Read-only fetch of today's journal entry. Returns `null` when missing.
- **Args**: `{}` (timezone is taken from `journal_tz` config).
- **Returns**: `EntityView | null`.
- **Errors**: `-32603` internal.

### `people.get`
- **Description**: Fetch one person by exact slug OR fuzzy name. Exactly one of `slug` or `name` must be provided.
- **Args**: `{ slug?: string, name?: string }`
- **Returns**: `EntityView | null`.
- **Errors**: `-32602` invalid args; `-32603` internal.

### `inbox.list`
- **Description**: List inbox items, newest first.
- **Args**: `{ limit?: number, cursor?: string, since?: string (YYYY-MM-DD) }`
- **Returns**: `Page<EntitySummary>`.
- **Errors**: `-32602` invalid args; `-32603` internal.

## Write tools (scope: `kb:write`)

All write tools accept an optional `dry_run: bool` and return `WriteResult`
with `{path, blob_sha, commit_sha?, diff, dry_run, entity?, task?, id_marker?, next_task?}`.
Common errors: `-32001` path_denied/not_found, `-32002` conflict (stale
`expected_sha`), `-32003` policy_violation, `-32004` mutation, `-32603` internal.

### `inbox.capture`
- **Args**: `{ title?: string, body: string, tags?: string[], dry_run?: bool }`
- **Returns**: `WriteResult` with `entity` populated.

### `tasks.create`
- **Args**: `{ parent: { path: string } | { kind: string, slug: string }, text: string, due?: string, scheduled?: string, start?: string, priority?: string, recurrence?: string, tags?: string[], dry_run?: bool }`
- **Returns**: `WriteResult` with `task` + fresh `id_marker`.

### `tasks.update`
- **Args**: `{ id_marker: string, patch: { text?: string, due?: string | null, scheduled?: string | null, start?: string | null, priority?: string | null, recurrence?: string | null, tags?: string[] }, expected_sha: string, path?: string, dry_run?: bool }`. For `due`, `scheduled`, `start`, `priority`, `recurrence`: omitting the key leaves the existing value untouched; sending the key with `null` clears it; sending the key with a value sets it.
- **Returns**: `WriteResult` with updated `task`.
- **Errors**: `-32002` conflict on stale `expected_sha`.

### `tasks.complete`
- **Args**: `{ id_marker: string, expected_sha: string, done_date?: string (YYYY-MM-DD), path?: string, dry_run?: bool }`
- **Returns**: `WriteResult` with completed `task` and `next_task` if recurrence applied.

### `journal.get_or_create_today`
- **Args**: `{ date?: string (YYYY-MM-DD), dry_run?: bool }` (defaults to today in `journal_tz`)
- **Returns**: `WriteResult` (no-op if entry already exists — `commit_sha` is null).

### `journal.append`
- **Args**: `{ date?: string (YYYY-MM-DD), heading?: string, body: string, expected_sha?: string, dry_run?: bool }`
- **Returns**: `WriteResult`.

### `projects.create`
- **Args**: `{ title: string, slug?: string, tags?: string[], goal?: string, initial_tasks?: { text: string, due?: string }[], dry_run?: bool }`
- **Returns**: `WriteResult` with `entity`.
- **Errors**: `-32001` path_denied if `projects/<slug>.md` already exists.

### `projects.update_status`
- **Args**: `{ slug: string, status: string, expected_sha: string, confirm?: bool, dry_run?: bool }` (status ∈ `active|paused|done`)
- **Returns**: `WriteResult`. `status=done` triggers the three-commit archive flow.
- **Errors**: `-32005` confirm_required if archiving without `confirm: true`.

### `projects.append_note`
- **Args**: `{ slug: string, text: string, expected_sha?: string, dry_run?: bool }`
- **Returns**: `WriteResult`.

### `people.create`
- **Args**: `{ name: string, slug?: string, tags?: string[], birthday?: string, dry_run?: bool }`
- **Returns**: `WriteResult` with `entity`.

### `people.append_note`
- **Args**: `{ slug: string, text: string, expected_sha?: string, dry_run?: bool }`
- **Returns**: `WriteResult`.

## Admin tools (scope: `kb:admin`)

### `kb.health`
- **Description**: Structured server status — version, uptime, repo head, watcher lag, last write outcome, index counts.
- **Args**: `{}`
- **Returns**: `{ version, uptime_seconds, kb_path, kb_repo_head, kb_repo_dirty, kb_repo_unpushed_commits, index_entities, index_tasks, watcher_lag_ms, last_write_outcome? }`
- **Errors**: `-32603` if invoked on a server instance without health state.

## Stubs (scope: `kb:write`, all return `-32000 not_implemented`)

These tools are registered with empty `{}` args so MCP clients can enumerate
them, but every call returns `not_implemented` with structured
`{reason, tool, planned_phase}`. Real implementations land post-launch.

- `areas.create` — planned_phase: post-launch
- `areas.update_status` — planned_phase: post-launch
- `areas.append_note` — planned_phase: post-launch
- `reference.create` — planned_phase: post-launch
- `reference.append_note` — planned_phase: post-launch
- `tasks.move` — planned_phase: post-launch
- `kb.backlinks` — planned_phase: post-launch
- `kb.related` — planned_phase: post-launch
- `kb.git_log` — planned_phase: post-launch
- `kb.diff_preview` — planned_phase: post-launch
- `archive.move` — planned_phase: post-launch
- `archive.restore` — planned_phase: post-launch

## Total surface

9 read + 11 write + 1 admin + 12 stubs = **33 tools**.
