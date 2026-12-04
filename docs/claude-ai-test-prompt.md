# Claude.ai release smoke test — `sklad-next` connector

Reusable manual test script for validating a new **sklad** release through the
real Claude.ai connector (OAuth + Streamable HTTP), not just `cargo test`.

## How to use

1. Deploy the release you want to test.
2. In Claude.ai, ensure the **`sklad-next`** connector is added and authorized
   (OAuth + DCR completed). Point it at a **throwaway KB** — phases 2–6 write and
   mutate real entities.
3. Open a **fresh** Claude.ai chat with the connector enabled.
4. Paste each **Phase** prompt below one at a time, in order. Wait for completion
   before sending the next — later phases read back what earlier phases wrote.
5. Record results in the **Results log** at the bottom (copy the template per run).

Phases are ordered cheapest/safest → most destructive. Phases marked
**⚠️ DESTRUCTIVE** create, mutate, archive, or complete real entities. Skip them
only if running against a KB you care about.

The connector exposes 20 tools (see `docs/src/content/docs/reference/mcp-tools.md`). Every tool below
should return real data or a clean structured error — never a crash or timeout.

---

## Phase 0 — Discovery & health

```text
Using the sklad-next connector, run these and report each result verbatim:
1. List every tool the connector exposes.
2. Call kb_ping.
3. Call kb_health.
4. Call kb_kinds.

For each: did it succeed, and what did it return? Confirm the tool list
contains all of: kb_ping, kb_search, kb_read, kb_grep, kb_list, kb_kinds,
kb_next, kb_backlinks, kb_related, kb_git_log, kb_create, kb_edit,
inbox_capture, journal_append, share_create, share_list, share_revoke,
kb_health, archive_move, archive_restore.
Also quote the "KB conventions" part of the server instructions you received.
```

**Pass:** all four calls succeed; tool list complete; `kb_health` reports the KB
reachable and indexed; the conventions name the KB's kinds and task syntax.

---

## Phase 1 — Read-only on current state

```text
Using sklad-next, run these read-only tools and summarize each result:
1. kb_list with kind "project".
2. kb_search for the term "test".
3. kb_grep for the regex "^## " limited to "projects/**", at most 10 matches.
4. kb_next.
5. kb_read on the first project kb_list returned, then kb_read on one of its
   sections by heading.

Report whether each returned cleanly. An empty KB returning empty lists is a
pass — note if anything errors instead of returning empty.
```

**Pass:** every read tool returns a well-formed result (possibly empty); no errors
on empty collections; `kb_read` returns a `blob_sha` and a line range.

---

## Phase 2 — ⚠️ DESTRUCTIVE: write happy path

```text
Using sklad-next, create the following test entities. Report the returned
path and any violations for each:
1. inbox_capture — capture a note: "Smoke-test inbox item from release test".
2. kb_create — a project titled "Release Smoke Test Project", with a body
   that has a task "Verify smoke test passes" due in 3 days, written in the
   task syntax the conventions describe.
3. journal_append — append "Ran release smoke test" to today's journal.
4. kb_create — a person "Smoke Tester".
5. kb_create — a reference "Smoke Test Reference Doc" in a topic directory,
   whose body links to the project with a root-relative link.
6. kb_create — an area "Smoke Test Area".

Report the path of every created file so later phases can reference them.
```

**Pass:** all six writes succeed with no error-level violations; one git commit
per write (verified in Phase 3).

---

## Phase 3 — Read back & verify links

```text
Using sklad-next, verify the Phase 2 writes landed:
1. kb_read each created file.
2. kb_search for "Smoke" — confirm the new files appear.
3. kb_next — confirm the task with the 3-day due date appears as upcoming.
4. kb_backlinks on the project — confirm the reference links to it.
5. kb_git_log — confirm the recent writes show as commits.

Report any file that cannot be read back or any missing link.
```

**Pass:** every created file is readable; search and `kb_next` reflect them; the
backlink shows; git log shows the commits.

---

## Phase 4 — ⚠️ DESTRUCTIVE: edits

```text
Using sklad-next, exercise kb_edit on the Phase 2 files. Read each file with
kb_read first and pass its blob_sha as expected_sha:
1. Rename the task to "Verify smoke test passes (edited)".
2. Set the project's state field to another valid value, per the conventions.
3. Add a dated note under the person's notes section.
4. Preview an edit to the area with dry_run: true; confirm the file is unchanged.
5. Complete the task the way the conventions say (marker and done date).
6. Repeat one edit with the old blob_sha and report the error.

Report success/failure of each and the resulting state.
```

**Pass:** each edit commits once and reads back; `dry_run` returns a diff without
committing; the stale `expected_sha` is a conflict; the completed task leaves
`kb_next`.

---

## Phase 5 — ⚠️ DESTRUCTIVE: archive round-trip

```text
Using sklad-next:
1. archive_move — archive the "Smoke Test Reference Doc".
2. kb_list for its kind — confirm it no longer shows.
3. archive_restore — restore it.
4. kb_read — confirm it is back at its path.

Report each step's result.
```

**Pass:** archive hides the file from listings; restore brings it back intact.

---

## Phase 6 — Edge cases & error handling

```text
Using sklad-next, deliberately send bad input and report how each is handled:
1. kb_read with a path that does not exist, and with ".kb/framework.toml".
2. kb_list with an invalid kind value (e.g. "banana").
3. kb_create with kind "project" and the title of the existing smoke project.
4. kb_edit with an old_str that occurs twice in the file.
5. kb_grep with the pattern "(".

For each: did the server return a clean, structured error message, or did it
crash / hang / return something confusing?
```

**Pass:** every bad input yields a clear structured error; no crashes, no hangs,
no leaked internals.

---

## Results log template

Copy this block per release run and fill it in.

```
### Run: <date> — release <version / commit sha>
Deployment: <url / env>
Connector: sklad-next  | OAuth re-auth needed: yes/no

Phase 0  Discovery & health        [ ] pass  [ ] fail   notes:
Phase 1  Read-only current state    [ ] pass  [ ] fail   notes:
Phase 2  Write happy path           [ ] pass  [ ] fail   notes:
Phase 3  Read back & verify links   [ ] pass  [ ] fail   notes:
Phase 4  Mutation & lifecycle       [ ] pass  [ ] fail   notes:
Phase 5  Archive round-trip         [ ] pass  [ ] fail   notes:
Phase 6  Edge cases & errors        [ ] pass  [ ] fail   notes:

Created test entities (for cleanup): <ids>
Overall: [ ] ship  [ ] block
Bugs filed: <links>
```
