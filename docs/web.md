# Web surface

A read-only HTML view of the knowledge base, with exactly two access tiers.
**Off by default.**

| Tier  | Routes                     | Who reaches it                        |
| ----- | -------------------------- | ------------------------------------- |
| Owner | `GET /`, `GET /search`, `GET /<vault path>`, `/links` | Whoever reaches the listener |
| Share | `GET /s/<id>`              | Anyone holding a minted, unrevoked link |
| Assets | `GET /s/assets/<file>`    | Both tiers: the stylesheet and fonts |

Nothing here writes to the knowledge base. Pages are rendered from the git
working tree on every request, so an edit made in Obsidian a moment ago shows
up on the next reload. The only thing the owner tier changes is the share-link
registry ([minting from the browser](#minting-from-the-browser)).

## Enabling it

```toml
[web]
enabled = true
public_base_url = "https://kb.example.com"
```

or `SKLAD_WEB__ENABLED=true`, `SKLAD_WEB__PUBLIC_BASE_URL=https://kb.example.com`.

`public_base_url` is required when enabled — the server cannot infer its own
external hostname, and without it a minted link has no URL to send.

> **Deployment contract.** The owner tier performs **no in-process
> authentication**. Everyone who reaches the port reads the entire knowledge
> base. Access control belongs at the edge — in the reference deployment the
> Traefik `chain-authelia-auth` forwardAuth middleware on the WAN entrypoint,
> with LAN and VPN entrypoints trusted by network position. The server
> deliberately does not inspect `Remote-User` or any other forwarded identity
> header: requiring one would break the LAN and VPN paths that never traverse
> Authelia. Turning `web.enabled` on is an explicit statement that the network
> placement is right.

## Owner tier

- Every owner page carries a sidebar: the vault as a collapsible tree
  (Projects, Areas, Reference, People, Journal, Inbox), labelled by each note's
  first `# heading`, with the current page highlighted and its folders open.
  Each section shows how many items it holds. A folder project is one node
  whose children are its pages. Folders read as words (`home-lab` → "Home
  lab", journal months by name), and journal days list newest first. On a
  narrow screen a top bar replaces it and its "Menu" link slides the sidebar
  in — CSS `:target`, so it works without script.
- `/` is a dashboard for "today" (in `journal_tz`): open tasks due in the next
  7 days grouped by day; overdue tasks grouped by note, with their age, where
  recurring tasks are marked and a group whose tasks are all more than 30 days
  overdue (none recurring) folds into one "N stale tasks" line; active
  projects with their open-task count, next due task, and last change, dimmed
  after 21 quiet days; and the notes changed most recently. "Changed" is the
  file modification time the index records.
- `/search?q=` runs the same full-text search as `kb_search`. Pressing `/` on
  any page jumps to the search box.
- The sidebar has a theme switch (system, light, dark) and a full-width
  switch. Both are remembered per browser in `localStorage`.
- Fenced code blocks are highlighted server-side (both tiers) when the fence
  names a known language; colours follow the active theme.
- `/<vault path>` mirrors the vault: `/reference/nix/build-from-drv-path`
  serves `reference/nix/build-from-drv-path.md`, and a directory-form entity
  serves its `index.md`. The `.md` suffix is accepted too.
- Anything that does not resolve to a Markdown file inside the KB — traversal,
  a non-Markdown target, a missing page — is a plain 404.
- Frontmatter is never emitted raw. A note page opens with breadcrumbs, its
  title, and a line of facts: status, the dates the vault shows, when the file
  last changed, its open-task count, and its path; then its tags. A note with
  three or more second- or third-level headings gets an "On this page"
  outline beside it on wide screens.
- Links resolve the way the index resolves them: root-relative
  (`[x](/reference/x.md)`, canonical), file-relative (`[log](log.md)`, against
  the note's own folder) and wikilinks. A link that resolves to nothing is
  left as written. Tasks render as (inert) checkboxes; their `@key(value)`
  tokens become labels (`@due(…)`, `@priority(…)`, `@every(…)`, …) and
  `@id(…)` is hidden. Below the note, "Linked from" lists the notes linking
  to it. Dataview blocks are hidden
  entirely, and raw HTML inside a note is escaped. An `![[embed]]` renders as
  a link to its target rather than inline — the transclusion is not followed.
- `/healthz`, `/readyz`, `/mcp`, `/s`, and `/.well-known` keep precedence over
  the page fallback.

## Assets

The stylesheet and the fonts (Geist and Geist Mono, SIL Open Font License,
Latin, Latin Extended, and Cyrillic subsets) are compiled into the binary and
served from `/s/assets/`, with year-long immutable caching; the stylesheet's
URL carries a hash of its content. Pages load nothing from third parties.
They live under `/s/` so that an edge rule letting share recipients reach
`/s/<id>` lets them fetch the styling too; if the edge only passes the exact
share path, a shared page still renders, unstyled.

## Share links

A link is a row in the `shares` table of the auth database. Minting writes a
row; revoking sets a timestamp. No commit, no cryptography, no key rotation,
and no frontmatter flag is involved either way.

Mint from the browser (below), through the MCP tools (`share_create`,
`share_list`, `share_revoke`, all `kb:write`), or with the CLI:

```sh
sklad share create reference/books/rust-book --label "sent to Jane"
sklad share create --label "sent to Jane"   # pick the page from a fuzzy list
sklad share list [--include-revoked]
sklad share revoke <id>
```

### Minting from the browser

Every note page has a **Share** button beside its title. It opens a panel
with a "Who is it for?" field and the note's live links, each with its URL, a
copy button, when it was created and last opened, and a revoke button.
**Shared links** at the foot of the sidebar opens `/links`, every live link
across the vault, newest first.

- A label is required. Asking again with a label the note already has a live
  link for (ignoring case and surrounding spaces) gives back that link instead
  of minting a second one — one link per recipient. A revoked link is never
  handed back. The CLI and MCP tools keep minting a fresh link every time.
- `POST /links` (`path`, `label`) and `POST /links/<id>/revoke` (`back`) are
  plain HTML forms answered with a redirect, so they work without script.
- These routes inherit the owner tier's contract: **no in-process
  authentication**, so whoever reaches the owner tier can mint links, and a
  link is reachable by anyone it is sent to. That is no more than they could
  already do by copying the page.
- They do refuse cross-site requests, so a page on another site cannot make
  the owner's browser mint or revoke a link: a write must carry
  `Sec-Fetch-Site: same-origin`, or, from a browser that sends no fetch
  metadata, an `Origin` matching `Host`. A request with neither — `curl`, a
  script — gets 403; use the CLI or the MCP tools instead.

Semantics:

- Minting the same page twice creates two independent links, so two recipients
  can be tracked and revoked separately.
- Link ids are stored in plaintext, deliberately: a link exposes one page the
  owner chose to share, so a database leak is no worse than the sharing already
  done — and plaintext is what lets `share list` show live URLs to resend.
- Revoking is instant and never deletes the row, so the record of what was
  shared with whom survives.
- There is no expiry column and no path allowlist. Any page may be minted; the
  deliberate act of minting is the only guard.

A shared page shows the note and nothing else: no tags, no dates, no path, no
script, and the theme follows the recipient's OS. Any link back into the
knowledge base is flattened to text — wikilinks, embeds, and hand-written
Markdown links alike — so a recipient cannot navigate out of the page they
were sent. Flattened links keep a dotted underline and a "Not included in
this share" tooltip, so the reader can tell a reference was there. Links to
other sites, and anchors within the page itself, stay clickable. It carries
`noindex` (meta tag and `X-Robots-Tag` header), `Cache-Control: no-store`, a
"Shared note · read-only" bar, and a footer explaining the dotted links.

**Every failure on `/s/<id>` is the same 404** — unknown id, revoked link,
malformed id, and a page whose file is gone are byte-identical from outside, so
nobody can probe which links or pages exist. The distinction is recorded in
`sklad_share_lookup_failures_total{reason}` and the logs only. The accepted
cost: a recipient holding a revoked link cannot tell revocation from deletion.

## Backups

Share links live in `state/auth.sqlite`, alongside bearer tokens — the file the
[backup procedure](./operations.md#backups) already covers. **Losing it revokes
every link as well as every token.** The search index is not on disk at all; it
is rebuilt in memory on boot.

## Not built

Public (indexable) pages, roles, path allow/denylists, link expiry, signed or
stateless tokens, editing from the browser, backlinks, tag browsing,
attachments, dataview evaluation, sitemaps, OpenGraph tags, feeds, and
`archive/` in the sidebar (archived notes are not indexed). The share tier
never gets the sidebar or search.
