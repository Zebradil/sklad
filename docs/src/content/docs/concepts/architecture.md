---
title: How sklad works
description: The git working tree as the source of truth, the in-memory index, how writes are committed, and how an MCP request flows through the server.
---

sklad is one binary, `sklad`. Its local commands (`search`, `query`, `check`, `new`, and the rest) read a knowledge base directly from disk. `sklad serve` runs a long-lived server over the same files that answers MCP clients and, when enabled, browsers.

## Files and git are the source of truth

A knowledge base is a directory of Markdown files with YAML frontmatter, tracked by git, plus its definition in `.kb/framework.toml`. sklad keeps no other copy of your notes: no database of documents, nothing that has to be exported. You can edit the files in any editor, sync them with git, and sklad reads what is there. The only state of its own is the token database (`auth_db_path`), which holds bearer tokens and share links.

What the files mean comes from the definition: which kinds exist, where each lives, which fields it has. See [the framework definition](../framework-definition/).

## The index

Search, queries, links, and tasks are answered from an index of every document, held in memory. It is built whole on start and swapped in at once, so a request always sees one consistent snapshot, and a rebuild never blocks readers. The server rebuilds it:

- after each of its own writes;
- when the file watcher sees a change made behind its back, such as an edit in another editor or a `git pull`, within about 250 ms (unless `watch` is off);
- after an automatic pull that moved `HEAD`.

The CLI builds the same index on every command; `sklad stats` shows its size and build time.

## How the server writes

Every write tool, such as `kb_edit` or `inbox_capture`, goes through one pipeline:

1. **Lock** the file with an advisory lock file next to it (`.sklad.lock.<name>`), so two writers cannot interleave.
2. **Check for conflicts.** A caller may pass the `expected_sha` of the version it read. If the file changed since, the write fails with error `-32002` and returns the current SHA, and nothing is overwritten.
3. **Scan** the new content with the `[policy]` rules for secrets and personal data. A blocking hit fails the write with `-32003`.
4. **Write atomically**: to a temporary file next to the target (`.sklad.tmp.*`), then rename it into place.
5. **Commit** the change to git.
6. **Push** the commit when `git.auto_push` is on, and rebuild the index.

`sklad init` adds the lock and temporary file patterns to `.gitignore`, and the server refuses to start without them, so these sidecar files never end up in a commit.

When other machines push to the same remote, `git.auto_pull` fetches and integrates their commits on a timer while holding off writes, see [Keep the checkout in sync](../../guides/operations/#keep-the-checkout-in-sync).

## An MCP request

1. A client sends JSON-RPC to `POST /mcp` over the Streamable HTTP transport, with a bearer token.
2. The authentication layer resolves the token: `kbsk_…` tokens against the token database, anything else as an OAuth JWT. Failure is HTTP 401.
3. The handler checks the scope the tool needs (`kb:read`, `kb:write`, or `kb:admin`) and refuses with `-32001` when it is missing.
4. The tool runs against the index snapshot, or through the write pipeline.
5. The call is logged as one structured line and counted in the metrics.

The MCP server's instructions, which every client receives on connecting, include the conventions generated from the definition, so an agent knows where each kind of note goes before it writes. See [Authenticate MCP clients](../../guides/authentication/) and [Operate a running server](../../guides/operations/) for the details of steps 2 and 5.

## Endpoints

| Path | Purpose |
| --- | --- |
| `/mcp` | MCP over Streamable HTTP |
| `/healthz`, `/readyz` | Liveness and readiness |
| `/.well-known/oauth-protected-resource…` | OAuth metadata, only with OAuth enabled |
| `/`, `/<note path>`, `/search`, `/links` | The owner tier of the web view, only when enabled |
| `/s/<id>` | Shared pages, only when the web view is enabled |

Metrics are served on a separate listener, `metrics_listen`.

By default the server accepts only requests whose `Host` is `localhost`, `127.0.0.1`, or `::1`, plus the host of the OAuth resource URL when OAuth is on. Behind a proxy with a public name and no OAuth, set `allowed_hosts`, see the [configuration reference](../../reference/configuration/).
