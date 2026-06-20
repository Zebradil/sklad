# Claude.ai release smoke test — `kb-mcp-next` connector

Reusable manual test script for validating a new **know-mcp** release through the
real Claude.ai connector (OAuth + Streamable HTTP), not just `cargo test`.

## How to use

1. Deploy the release you want to test.
2. In Claude.ai, ensure the **`kb-mcp-next`** connector is added and authorized
   (OAuth + DCR completed). Point it at a **throwaway KB** — phases 2–6 write and
   mutate real entities.
3. Open a **fresh** Claude.ai chat with the connector enabled.
4. Paste each **Phase** prompt below one at a time, in order. Wait for completion
   before sending the next — later phases read back what earlier phases wrote.
5. Record results in the **Results log** at the bottom (copy the template per run).

Phases are ordered cheapest/safest → most destructive. Phases marked
**⚠️ DESTRUCTIVE** create, mutate, archive, or complete real entities. Skip them
only if running against a KB you care about.

All 33 tools are implemented (no stubs as of sub-plan 10). Every tool below
should return real data or a clean structured error — never a crash, timeout, or
`not_implemented`.

---

## Phase 0 — Discovery & health

```text
Using the kb-mcp-next connector, run these and report each result verbatim:
1. List every tool the connector exposes.
2. Call kb_ping.
3. Call kb_health.
4. Call kb_kinds.

For each: did it succeed, and what did it return? Confirm the tool list
contains all of: kb_ping, kb_health, kb_kinds, kb_list, kb_search, kb_get,
kb_related, kb_backlinks, kb_git_log, kb_diff_preview, inbox_capture,
inbox_list, journal_get_today, journal_get_or_create_today, journal_append,
tasks_create, tasks_update, tasks_complete, tasks_move, tasks_list_due,
projects_create, projects_update_status, projects_append_note, people_create,
people_get, people_append_note, areas_create, areas_update_status,
areas_append_note, reference_create, reference_append_note, archive_move,
archive_restore.
```

**Pass:** all four calls succeed; tool list complete; `kb_health` reports the KB
reachable and indexed.

---

## Phase 1 — Read-only on current state

```text
Using kb-mcp-next, run these read-only tools and summarize each result:
1. kb_list with no kind filter, then kb_list with kind "project".
2. kb_search for the term "test".
3. inbox_list.
4. journal_get_today.
5. tasks_list_due.

Report whether each returned cleanly. An empty KB returning empty lists is a
pass — note if anything errors instead of returning empty.
```

**Pass:** every read tool returns a well-formed result (possibly empty); no errors
on empty collections; `journal_get_today` returns today's entry or a clean
"no entry yet" signal.

---

## Phase 2 — ⚠️ DESTRUCTIVE: write happy path

```text
Using kb-mcp-next, create the following test entities. Report the returned ID
/ slug / path for each:
1. inbox_capture — capture a note: "Smoke-test inbox item from release test".
2. projects_create — project titled "Release Smoke Test Project".
3. tasks_create — task "Verify smoke test passes" owned by that project, due
   in 3 days.
4. journal_get_or_create_today, then journal_append — append a line
   "Ran release smoke test" to today's journal.
5. people_create — person "Smoke Tester".
6. reference_create — reference "Smoke Test Reference Doc".
7. areas_create — area "Smoke Test Area".

Report the identifier of every created entity so later phases can reference them.
```

**Pass:** all seven writes succeed and return stable identifiers; git commit
happens per write (verified in Phase 4).

---

## Phase 3 — Read back & verify links

```text
Using kb-mcp-next, verify the Phase 2 writes landed:
1. kb_get each created entity by its identifier.
2. kb_search for "Smoke" — confirm the new entities appear.
3. kb_list with kind "task" — confirm the new task shows.
4. tasks_list_due — confirm the task with the 3-day due date appears.
5. kb_related and kb_backlinks on the project — confirm the task links back
   to its project.
6. kb_git_log — confirm the recent writes show as commits.

Report any entity that cannot be read back or any missing link.
```

**Pass:** every created entity is retrievable; search/list/due reflect them; the
task is linked to its project via backlinks/related; git log shows the commits.

---

## Phase 4 — ⚠️ DESTRUCTIVE: mutation & lifecycle

```text
Using kb-mcp-next, exercise mutation tools on the Phase 2 entities:
1. tasks_update — change the task's title to "Verify smoke test passes (edited)".
2. projects_update_status — set the project status to active (or next valid state).
3. projects_append_note — append "status note" to the project.
4. people_append_note — append a note to "Smoke Tester"; then people_get to confirm.
5. areas_update_status and areas_append_note on the test area.
6. reference_append_note on the test reference.
7. kb_diff_preview — preview a change before committing it.
8. tasks_move — move the task (e.g. reassign owner/section).
9. tasks_complete — complete the task.

Report success/failure of each and the resulting state.
```

**Pass:** all mutations succeed and are reflected on read-back; `tasks_complete`
moves the task to done; `kb_diff_preview` returns a sane diff without committing.

---

## Phase 5 — ⚠️ DESTRUCTIVE: archive round-trip

```text
Using kb-mcp-next:
1. archive_move — archive the "Smoke Test Reference Doc".
2. kb_get / kb_list — confirm it no longer shows as active.
3. archive_restore — restore it.
4. kb_get — confirm it is active again.

Report each step's result.
```

**Pass:** archive hides the entity from active listings; restore brings it back
intact; no data loss across the round-trip.

---

## Phase 6 — Edge cases & error handling

```text
Using kb-mcp-next, deliberately send bad input and report how each is handled:
1. kb_get with a non-existent identifier.
2. kb_list with an invalid kind value (e.g. "banana").
3. tasks_create with a missing required field.
4. kb_search with an empty query.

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
Connector: kb-mcp-next  | OAuth re-auth needed: yes/no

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
