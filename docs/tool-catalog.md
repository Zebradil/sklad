# Tool catalog

This is the canonical list of MCP tools exposed by `kb-mcp`. An integration
test (`crates/server/tests/tool_catalog.rs`) fails CI if any registered tool
is missing an entry below.

## Read tools (scope: `kb:read`)

### `kb_ping`
- **Description**: Health-check — returns server version and current time.
- **Args**: none
- **Returns**: `{ ok, server_version, server_time }` as JSON text.
- **Errors**: none.

### `kb_search`
- **Description**: Full-text search over entities and tasks (FTS5, `porter unicode61` tokenizer — terms are stemmed).
- **Args**: `{ query: string, kinds?: string[], status?: string, tags?: string[], limit?: number, cursor?: string }` (cursor is reserved; not yet honored)
- **Matching**: every term is required first (FTS5 implicit AND). If that returns nothing, one widened retry runs matching *any* term as a prefix (`"nix"* OR "drv"*`), so a single bad or half-typed term doesn't empty the page. Filters apply to both passes.
- **Returns**: `Vec<SearchHit>` with `{path, kind, slug, snippet, rank, blob_sha}`.
- **Errors**: `-32602` invalid args; `-32603` internal.

### `kb_list`
- **Description**: List entities of a given kind. Pagination via opaque cursors. The aliases `project`/`area` expand to include their `_dir` form.
- **Args**: `{ kind: Kind, status?: string, tags?: string[], since?: string (YYYY-MM-DD), limit?: number, cursor?: string }` — `kind` is a schema enum; call `kb_kinds` for the values.
- **Returns**: `Page<EntitySummary>` — `{ items, next_cursor? }`.
- **Errors**: `-32602` invalid args (incl. malformed cursor / unknown kind); `-32603` internal.

### `kb_kinds`
- **Description**: Enumerate every entity kind accepted by `kb_list` / `kb_search`, with descriptions and alias expansion. No args.
- **Args**: `{}`
- **Returns**: `{ kinds: { name: string, description: string, expands_to: string[] }[] }`.
- **Errors**: `-32603` internal.

### `kb_get`
- **Description**: Fetch an entity by path OR `{kind, slug}`. Returns `null` if missing.
- **Args**: `{ path: string } | { kind: string, slug: string }`
- **Returns**: `EntityView` with `frontmatter`, `body`, `structured`, `blob_sha`, `mtime`.
- **Errors**: `-32602` invalid args; `-32603` internal.

### `tasks_list_due`
- **Description**: List tasks by due-date scope.
- **Args**: `{ scope: { kind: "today" } | { kind: "overdue" } | { kind: "upcoming", days?: number } | { kind: "range", from: string, to: string }, limit?: number, cursor?: string, include_done?: bool }`
- **Returns**: `Vec<TaskView>`.
- **Errors**: `-32602` invalid args; `-32603` internal.

### `journal_get_today`
- **Description**: Read-only fetch of today's journal entry. Returns `null` when missing.
- **Args**: `{}` (timezone is taken from `journal_tz` config).
- **Returns**: `EntityView | null`.
- **Errors**: `-32603` internal.

### `people_get`
- **Description**: Fetch one person by exact slug OR fuzzy name. Exactly one of `slug` or `name` must be provided.
- **Args**: `{ slug?: string, name?: string }`
- **Returns**: `EntityView | null`.
- **Errors**: `-32602` invalid args; `-32603` internal.

### `inbox_list`
- **Description**: List inbox items, newest first.
- **Args**: `{ limit?: number, cursor?: string, since?: string (YYYY-MM-DD) }`
- **Returns**: `Page<EntitySummary>`.
- **Errors**: `-32602` invalid args; `-32603` internal.

### `kb_backlinks`
- **Description**: Find entities whose body references a target via Obsidian wikilinks (`[[X]]`, `[[X|alias]]`, `[[X#sec]]`) or markdown links pointing at the target's path. Scans every entity body.
- **Args**: `{ target: string, limit?: number }` — `target` is a path, slug, or title (matched case-insensitively).
- **Returns**: `{ items: { path, kind, slug, matches: string[] }[] }`.
- **Errors**: `-32602` invalid args; `-32603` internal.

### `kb_related`
- **Description**: Find entities related to a source entity, ranked by shared-tag overlap (descending, then path).
- **Args**: `{ path: string } | { kind: string, slug: string }` plus optional `limit?: number`.
- **Returns**: `{ source_path, items: { path, kind, slug, shared_tags: string[], shared_count }[] }`.
- **Errors**: `-32602` invalid args (incl. source not found); `-32603` internal.

### `kb_git_log`
- **Description**: Recent commit history of the KB repo, newest first, optionally filtered to commits touching a path.
- **Args**: `{ limit?: number, path?: string }`
- **Returns**: `{ commits: { sha, short_sha, author, email, time, summary, message }[] }`.
- **Errors**: `-32603` internal.

## Write tools (scope: `kb:write`)

All write tools accept an optional `dry_run: bool` and return `WriteResult`
with `{path, blob_sha, commit_sha?, pushed?, diff, dry_run, entity?, task?, id_marker?, next_task?}`.
`pushed` is present when a commit was made and auto-push is enabled: the write
waits for its `git push`, and `false` means the commit is saved on the server
but has not reached the remote (the write itself still succeeded).
Common errors: `-32001` path_denied/not_found, `-32002` conflict (stale
`expected_sha`), `-32003` policy_violation, `-32004` mutation, `-32603` internal.

Two behaviors shared across these tools:

- **`tags` always reach the frontmatter.** Entity bodies come from
  `templates/*.md`, so a template that hardcodes `tags: []` or omits the key
  would otherwise swallow the argument. After rendering, an empty or missing
  `tags:` is filled in from the `tags` argument; a `tags:` the template already
  populated (via `{{tags}}`) wins.
- **`*_append_note` demotes the note's own headings.** Each call files its text
  under a dated `### <date>` entry in the entity's `## Notes` section, so the
  text's shallowest heading is shifted to `####` and the rest keep their
  relative depth. Headings inside fenced code blocks are left alone. Without
  this a `## Section` in the text would become the section boundary the *next*
  append inserts against, reparenting the earlier entry's body.

Templates are rendered with `{{var}}` substitution. Alongside the per-tool
variables, `{{date:FORMAT}}` is supported with Moment.js tokens (`YYYY`, `YY`,
`MMMM`, `MMM`, `MM`, `dddd`, `ddd`, `DD`, `HH`, `mm`, `ss`) so the same file
works as an Obsidian Templater template. Any other unknown placeholder is left
verbatim so the authoring mistake is visible.

### `inbox_capture`
- **Args**: `{ title?: string, body: string, tags?: string[], dry_run?: bool }`
- **Returns**: `WriteResult` with `entity` populated.

### `tasks_create`
- **Args**: `{ parent: { path: string } | { kind: string, slug: string }, text: string, due?: string, scheduled?: string, start?: string, priority?: string, recurrence?: string, tags?: string[], dry_run?: bool }`
- **Returns**: `WriteResult` with `task` + fresh `id_marker`.

### `tasks_update`
- **Args**: `{ id_marker: string, patch: { text?: string, due?: string | null, scheduled?: string | null, start?: string | null, priority?: string | null, recurrence?: string | null, tags?: string[] }, expected_sha: string, path?: string, dry_run?: bool }`. For `due`, `scheduled`, `start`, `priority`, `recurrence`: omitting the key leaves the existing value untouched; sending the key with `null` clears it; sending the key with a value sets it.
- **Returns**: `WriteResult` with updated `task`.
- **Errors**: `-32002` conflict on stale `expected_sha`.

### `tasks_complete`
- **Args**: `{ id_marker: string, expected_sha: string, done_date?: string (YYYY-MM-DD), path?: string, dry_run?: bool }`
- **Returns**: `WriteResult` with completed `task` and `next_task` if recurrence applied.

### `journal_get_or_create_today`
- **Args**: `{ date?: string (YYYY-MM-DD), dry_run?: bool }` (defaults to today in `journal_tz`)
- **Returns**: `WriteResult` (no-op if entry already exists — `commit_sha` is null).

### `journal_append`
- **Args**: `{ date?: string (YYYY-MM-DD), heading?: string, body: string, expected_sha?: string, dry_run?: bool }`
- **Returns**: `WriteResult`.

### `projects_create`
- **Args**: `{ title: string, slug?: string, tags?: string[], goal?: string, initial_tasks?: { text: string, due?: string }[], dry_run?: bool }`
- **Returns**: `WriteResult` with `entity`.
- **Errors**: `-32001` path_denied if `projects/<slug>.md` already exists.

### `projects_update_status`
- **Args**: `{ slug: string, status: string, expected_sha: string, confirm?: bool, dry_run?: bool }` (status ∈ `active|paused|done`)
- **Returns**: `WriteResult`. `status=done` triggers the three-commit archive flow.
- **Errors**: `-32005` confirm_required if archiving without `confirm: true`.

### `projects_append_note`
- **Args**: `{ slug: string, text: string, expected_sha?: string, dry_run?: bool }`
- **Returns**: `WriteResult`.

### `people_create`
- **Args**: `{ name: string, slug?: string, tags?: string[], birthday?: string (ISO `YYYY-MM-DD`), dry_run?: bool }`
- **Returns**: `WriteResult` with `entity`.

### `people_append_note`
- **Args**: `{ slug: string, text: string, expected_sha?: string, dry_run?: bool }`
- **Returns**: `WriteResult`.

### `areas_create`
- **Description**: Create `areas/<slug>.md` from `templates/area.md` (falls back to a built-in body). Mirrors `projects_create`.
- **Args**: `{ title: string, slug?: string, tags?: string[], dry_run?: bool }`
- **Returns**: `WriteResult` with `entity`.
- **Errors**: `-32001` path_denied if `areas/<slug>.md` already exists.

### `areas_update_status`
- **Description**: Update area frontmatter status. Mirrors `projects_update_status`.
- **Args**: `{ slug: string, status: string, expected_sha: string, confirm?: bool, dry_run?: bool }` (status ∈ `active|paused|done`).
- **Returns**: `WriteResult`. `status=done` triggers the three-commit archive flow to `archive/areas/<slug>.md`.
- **Errors**: `-32005` confirm_required if archiving without `confirm: true`.

### `areas_append_note`
- **Args**: `{ slug: string, text: string, expected_sha?: string, dry_run?: bool }`
- **Returns**: `WriteResult`. Appends a dated note under `## Notes`.

### `reference_create`
- **Description**: Create `reference/<slug>.md` (nested slug like `books/rust-book` allowed) from `templates/reference.md` (falls back to a built-in body). Pass `body` to write a whole note in one call and one commit — prefer it over create-then-append.
- **Args**: `{ title: string, slug?: string, tags?: string[], body?: string, dry_run?: bool }`
- **Returns**: `WriteResult` with `entity`.
- **Notes**: `body` is appended verbatim below the rendered template, so its headings keep their level and nest under the note's `# Title`.
- **Errors**: `-32001` path_denied if the file already exists; `-32602` invalid slug.

### `reference_append_note`
- **Args**: `{ slug: string, text: string, expected_sha?: string, dry_run?: bool }`
- **Returns**: `WriteResult`. Appends a dated note under `## Notes`.

### `tasks_move`
- **Description**: Move a task line from one parent entity's `## Tasks` section to another's. Two commits: remove from source (under `expected_sha`), then insert into the destination. The destination is pre-checked to exist before the source removal.
- **Args**: `{ id_marker: string, to: { path: string } | { kind: string, slug: string }, expected_sha: string, from_path?: string, dry_run?: bool }`
- **Returns**: `WriteResult` with `task` (projected at its new location) + `id_marker`.
- **Errors**: `-32002` conflict on stale source `expected_sha`; `-32602` invalid args (task/destination not found, same source & destination).

### `kb_diff_preview`
- **Description**: Preview the unified diff + policy verdict of a full-content write without committing. Runs the pipeline in `dry_run` mode (`Create` when the target is absent, else `ReplaceContent`).
- **Args**: `{ path: string, content: string }`
- **Returns**: `WriteResult` with `dry_run: true` and `diff` populated; `commit_sha` is null.
- **Errors**: `-32003` policy_violation; `-32603` internal.

### `share_create`
- **Description**: Mint a share link for one KB page. Returns the URL to send. Writes a registry row only — no commit, no key rotation, no change to the working tree.
- **Args**: `{ path: string, label?: string }` — `path` is a vault path with or without `.md`; a directory-form entity resolves to its `index.md`. `label` is free text recorded with the link (who it went to and why).
- **Returns**: `ShareView` — `{ id, path, url, label, created_at, last_used_at, revoked_at }`.
- **Errors**: `-32602` invalid_args when the path names no Markdown page inside the KB; `-32603` internal (also when the HTML surface is disabled, so no link could be served).
- **Note**: Minting the same page twice creates two independent links, so two recipients can be tracked and revoked separately.

### `share_list`
- **Description**: List share links with their page, label, URL, creation and last-used time.
- **Args**: `{ include_revoked?: boolean }` — revoked links are hidden by default.
- **Returns**: `{ links: ShareView[] }`, newest first.
- **Errors**: `-32603` internal.

### `share_revoke`
- **Description**: Revoke a share link by id. Takes effect immediately; no commit, no key rotation, and no other link is disturbed.
- **Args**: `{ id: string }`
- **Returns**: `{ id, revoked }` — `revoked` is `false` when the id was unknown or already revoked; revoking twice is not an error.
- **Errors**: `-32602` invalid_args on an empty id; `-32603` internal.

## Admin tools (scope: `kb:admin`)

### `kb_health`
- **Description**: Structured server status — version, uptime, repo head, watcher lag, last write outcome, index counts.
- **Args**: `{}`
- **Returns**: `{ version, uptime_seconds, kb_path, kb_repo_head, kb_repo_dirty, kb_repo_unpushed_commits, index_entities, index_tasks, watcher_lag_ms, last_write_outcome? }`
- **Errors**: `-32603` if invoked on a server instance without health state.

### `archive_move`
- **Description**: Move an entity to `archive/<path>`. Destructive. Copies the file under `archive/` first, then deletes the original (two commits).
- **Args**: `{ path: string, expected_sha?: string, confirm?: bool, dry_run?: bool }`
- **Returns**: `WriteResult` with `entity` = `{ archived_path, former_path }`.
- **Errors**: `-32005` confirm_required without `confirm: true`; `-32001` not_found; `-32002` conflict on stale `expected_sha`.

### `archive_restore`
- **Description**: Inverse of `archive_move`. Recreates the entity at its original path from `archive/<path>`, then deletes the archived copy.
- **Args**: `{ path: string, dry_run?: bool }` (a leading `archive/` is stripped).
- **Returns**: `WriteResult` with `entity` = `{ restored_path, former_archive_path }`.
- **Errors**: `-32001` not_found (no archived copy); `-32001` path_denied if the original path already exists.

## Total surface

12 read + 21 write + 3 admin = **36 tools**.
