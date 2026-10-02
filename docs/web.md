# Web surface

A read-only HTML view of the knowledge base, with exactly two access tiers.
**Off by default.**

| Tier  | Routes                     | Who reaches it                        |
| ----- | -------------------------- | ------------------------------------- |
| Owner | `GET /`, `GET /search`, `GET /<vault path>` | Whoever reaches the listener |
| Share | `GET /s/<id>`              | Anyone holding a minted, unrevoked link |

Nothing here writes. Pages are rendered from the git working tree on every
request, so an edit made in Obsidian a moment ago shows up on the next reload.

## Enabling it

```toml
[web]
enabled = true
public_base_url = "https://kb.example.com"
```

or `KBMCP_WEB__ENABLED=true`, `KBMCP_WEB__PUBLIC_BASE_URL=https://kb.example.com`.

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
  first `# heading`, with the current page highlighted and its folders open. A
  folder project is one node whose children are its pages. Journal days list
  newest first. On a narrow screen the sidebar moves below the page, reached
  by a "Menu" link.
- `/` shows a search box, active projects, and open tasks that are overdue or
  due within the next 7 days. "Today" follows `journal_tz`.
- `/search?q=` runs the same full-text search as `kb_search`.
- The sidebar has a theme switch (auto, light, dark; auto follows the OS) and
  a "Wide" switch that drops the content width limit. Both are remembered per
  browser in `localStorage`.
- Fenced code blocks are highlighted server-side (both tiers) when the fence
  names a known language; colours follow the active theme.
- `/<vault path>` mirrors the vault: `/reference/nix/build-from-drv-path`
  serves `reference/nix/build-from-drv-path.md`, and a directory-form entity
  serves its `index.md`. The `.md` suffix is accepted too.
- Anything that does not resolve to a Markdown file inside the KB — traversal,
  a non-Markdown target, a missing page — is a plain 404.
- Frontmatter is never emitted raw; the page carries a compact header with the
  path, tags, and the dates the vault shows.
- Wikilinks are clickable, tasks render as (inert) checkboxes with their dates,
  dataview blocks are hidden entirely, and raw HTML inside a note is escaped.
  An `![[embed]]` renders as a link to its target rather than inline — the
  transclusion is not followed.
- `/healthz`, `/readyz`, `/mcp`, `/s`, and `/.well-known` keep precedence over
  the page fallback.

## Share links

A link is a row in the `shares` table of the auth database. Minting writes a
row; revoking sets a timestamp. No commit, no cryptography, no key rotation,
and no frontmatter flag is involved either way.

Mint through the surfaces that already carry authentication — the MCP tools
(`share_create`, `share_list`, `share_revoke`, all `kb:write`) or the CLI:

```sh
kb-mcp share create reference/books/rust-book --label "sent to Jane"
kb-mcp share create --label "sent to Jane"   # pick the page from a fuzzy list
kb-mcp share list [--include-revoked]
kb-mcp share revoke <id>
```

There is no HTTP minting endpoint: one would need an authentication mechanism
that does not exist yet.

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

A shared page shows the note and nothing else: no tags, no dates, no path. Any
link back into the knowledge base is flattened to plain text — wikilinks,
embeds, and hand-written Markdown links alike — so a recipient cannot navigate
out of the page they were sent. Links to other sites, and anchors within the
page itself, stay clickable. It carries `noindex` (meta tag and `X-Robots-Tag` header),
`Cache-Control: no-store`, and a footer saying it is a shared page.

**Every failure on `/s/<id>` is the same 404** — unknown id, revoked link,
malformed id, and a page whose file is gone are byte-identical from outside, so
nobody can probe which links or pages exist. The distinction is recorded in
`kbmcp_share_lookup_failures_total{reason}` and the logs only. The accepted
cost: a recipient holding a revoked link cannot tell revocation from deletion.

## Backups

Share links live in `state/auth.sqlite`, alongside bearer tokens — the file the
[backup procedure](./operations.md#backups) already covers. **Losing it revokes
every link as well as every token.** The registry is deliberately kept out of
`state/index.sqlite`, which is disposable and rebuilt on boot.

## Not built

Public (indexable) pages, roles, path allow/denylists, link expiry, signed or
stateless tokens, editing from the browser, backlinks, tag browsing,
attachments, dataview evaluation, sitemaps, OpenGraph tags, feeds, and
`archive/` in the sidebar (archived notes are not indexed). The share tier
never gets the sidebar or search.
