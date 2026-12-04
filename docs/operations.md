# Operations

## Logs

`sklad` writes one structured tracing event per tool call at INFO. With
`log_format=json` each line is a JSON object. Canonical field set:

| Field           | Type    | Notes                                                                 |
|-----------------|---------|-----------------------------------------------------------------------|
| `ts`            | string  | RFC3339, emitted by tracing's JSON formatter.                         |
| `request_id`    | string  | 8 hex chars, random per call — use to correlate related lines.        |
| `token_id`      | string  | 8-char id from the bearer token. `anonymous` if no token.             |
| `token_name`    | string  | Human label from token creation.                                      |
| `scopes_granted`| string  | Space-separated scopes (e.g. `"kb:read kb:write"`).                   |
| `tool`          | string  | Full tool name, e.g. `kb_edit`.                                       |
| `args_sha`      | string  | SHA-256 of canonical-JSON args (sorted keys). Empty if no args.       |
| `duration_ms`   | u64     | Wall-clock from dispatch to result.                                   |
| `outcome`       | string  | `success`, `tool_error`, `conflict`, `policy_violation`, `error`, `forbidden`, `unauthorized`. |
| `error_code`    | i64?    | JSON-RPC error code, set only when the dispatcher returns an `Err` (outcomes `conflict`, `policy_violation`, `error`, `forbidden`, `unauthorized`). `null` for `success` and `tool_error` (the latter carries an in-band `is_error` payload rather than a JSON-RPC error). |
| `commit_sha`    | string  | git commit oid for successful writes (empty otherwise).               |
| `path`          | string  | Affected KB-relative path for writes (empty for reads).               |
| `dry_run`       | bool    | `true` if the caller passed `dry_run: true`.                          |

The full request body is **not** logged at INFO. To inspect it, raise the
filter to TRACE for the offending tool (`RUST_LOG=sklad_tools=trace`).
`args_sha` lets you correlate without re-emitting payloads.

### Grepping

```sh
# All conflicts in the last hour
journalctl -u sklad --since '1 hour ago' | jq 'select(.outcome=="conflict")'

# All calls from a specific token
journalctl -u sklad | jq 'select(.token_id=="a1b2c3d4")'

# Slow tools (p99-ish, ad-hoc)
journalctl -u sklad | jq 'select(.duration_ms>1000) | {tool,duration_ms}'
```

## Metrics

Prometheus exposition on a separate localhost-only listener — default
`127.0.0.1:9090`. The main `/mcp` listener is unaffected.

Recommended alerts:

- `sklad_requests_total{outcome="error"}` rate > 1/min for 5 min.
- `sklad_write_conflicts_total` rate > 1/min for 5 min (indicates an
  off-server editor competing with the LLM).
- `sklad_policy_hits_total` rate > 0 — every block deserves a look.
- `histogram_quantile(0.99, sklad_request_duration_seconds_bucket)` > 1s.
- `sklad_watcher_events_total` flat for >1h while writes occur (watcher
  silent — restart).

Available metrics (label sets in parentheses):

- `sklad_requests_total{outcome}` — counter, every dispatched call.
- `sklad_request_duration_seconds{tool}` — histogram, buckets 1ms…10s.
- `sklad_tool_calls_total{tool,outcome}` — counter, per-tool.
- `sklad_write_conflicts_total{tool}` — counter.
- `sklad_policy_hits_total{category}` — counter (categories: `secret`,
  `email_address`, `phone_number`, `physical_address`; `unknown`
  indicates a policy_violation that propagated without a category field —
  investigate as a regression).
- `sklad_index_entities` — gauge, sampled every 30s.
- `sklad_index_tasks` — gauge, sampled every 30s.
- `sklad_watcher_events_total{kind}` — counter (kinds: `changed`,
  `removed`, `directory_removed`, `directory_changed`).
- `sklad_watcher_skipped_total{kind}` — counter; watcher events dropped
  because the file's on-disk mtime already matched the index (no reparse).
  A high ratio of skipped-to-events means the volume is emitting spurious
  notifications — see the `SKLAD_WATCH` section under Common failures.
- `sklad_git_repo_size_bytes` — gauge, sampled hourly.
- `sklad_share_views_total{tier,path}` — counter, successful web page views
  (`tier` is `owner` or `share`). See the cardinality note below.
- `sklad_share_lookup_failures_total{reason}` — counter, failed `/s/<id>`
  lookups (reasons: `unknown`, `revoked`, `malformed`, `missing_file`,
  `internal`). Externally all five are the same 404; this is the only place
  they are distinguishable, so it is how you tell a revoked link from a probe.

User-supplied values (paths, slugs) are **never** label values — only
bounded enums (`tool`, `outcome`, `kind`, `category`) — with one deliberate
exception: `sklad_share_views_total` carries the vault `path`. It is
incremented only after the path resolved to a real Markdown file inside the
KB, so a client cannot invent label values. The series count is not the live
KB size but every distinct path ever *viewed* since the process started,
including notes since renamed or deleted — bounded by the KB, but only reset
by a restart.

## Backups

Two files matter:

- `state/auth.sqlite` — token DB, and the share-link registry
  (see [web.md](./web.md)). Small, copy nightly.
  **Losing it effectively revokes every bearer token and every share link** —
  Claude Code and scripts will start getting 401s and need to re-pair via
  `sklad token create`, and every link handed out stops resolving. Include this file in the off-site rsync (it's already an
  SQLite file safe to copy while idle; for hot copies, snap via `sqlite3
  .backup` to avoid torn writes).
- The search index lives in memory and is rebuilt from the KB on boot and
  on every change; nothing to back up. A config that still sets
  `index_db_path` loads, with a startup warning; remove the setting.
- `state/git-key` — SSH deploy key used by `auto_push`. Treat like any
  other private key; back it up out-of-band (e.g. password manager).

The KB itself (`/data/know`) is a git working tree. When `SKLAD_GIT__AUTO_PUSH=true`
(sub-plan 09 default) every successful commit is pushed to the configured
remote before the write returns, and the write result's `pushed` field reports
the outcome; `kb_health.kb_repo_unpushed_commits` surfaces any
push failures (e.g. non-fast-forward when Obsidian Sync pushed in
parallel).

### Auto-pull (keeping a replica in sync)

When the same repo is updated by other writers (another replica, Obsidian
Sync, a CI job pushing to the remote), enable `git.auto_pull` so this
process periodically integrates those commits instead of going stale until
the next restart:

```toml
[git.auto_pull]
enabled       = true
interval_secs = 300       # clamped to [30, 86400]
strategy      = "rebase"  # "rebase" | "ff-only"
```

Or via env: `SKLAD_GIT__AUTO_PULL__ENABLED=true`,
`SKLAD_GIT__AUTO_PULL__STRATEGY=rebase`,
`SKLAD_GIT__AUTO_PULL__INTERVAL_SECS=300`.

Each tick runs `git fetch` then integrates the remote branch:

- **`rebase`** (default, for bidirectional writers): replays this replica's
  unpushed local commits on top of the fetched remote tip, then pushes them
  back (when `auto_push` is on). A conflict aborts the rebase cleanly — the
  working tree is never left with conflict markers — and surfaces as
  `kb_repo_behind_remote=1` + `sklad_git_pull_conflicts_total`.
- **`ff-only`** (for read-only replicas): integrates only when local has not
  diverged; otherwise skips and raises `kb_repo_behind_remote`.

Concurrency: the pull holds an exclusive gate that drains in-flight writes
and blocks new ones for the duration of the fetch+rebase+reindex, so the
rebase always runs against a clean tree. Writes are low-frequency, the gate
is write-preferring (no starvation), and a pull only reindexes when HEAD
actually moved. Shares `GIT_SSH_COMMAND` with auto-push.

Metrics: `sklad_git_pull_total{result=…}` (one of `up_to_date`, `updated`,
`diverged`, `fetch_failed`, `timeout`, `spawn_failed`, `stuck_state`),
`sklad_git_pull_conflicts_total`, and the `kb_repo_behind_remote` gauge.

A `stuck_state` result (a rebase conflict whose `--abort` also failed)
**halts the pull loop** and leaves the repo flagged behind: the tree may be
mid-rebase, so it is deliberately not reindexed. Resolve by hand (see the
non-fast-forward entry below) and restart the process.

### Suggested rsync target

```sh
# Daily — runs on the VPS, ships to off-site box.
rsync -av --delete /srv/know/state-mount/auth.sqlite \
                   /srv/know/state-mount/git-key \
                   backup@offsite.example:/backups/sklad/
```

## Deployment targets

Two supported topologies share the same image and config:

- **VPS / local** — `deploy/docker/compose.yml` + `deploy/caddy/Caddyfile`
  (Caddy terminates TLS, Logto + Postgres in the same stack). Runbook below.
- **Homelab k3s** — image pulled from `oci.zebradil.dev/zebradil/sklad`
  (published by `.github/workflows/oci.yml`), deployed via the
  [myks-homelab](https://github.com/zebradil/myks-homelab) GitOps repo. TLS +
  IPv6 ingress come from Traefik + cert-manager; Logto + Postgres run as k8s
  workloads. Two edge caveats specific to k3s: (1) the `/mcp` route and the
  Logto host **must not** sit behind the cluster's Authelia middleware —
  claude.ai cannot pass an interstitial; (2) set `SKLAD_OAUTH__JWKS_URI`
  explicitly to Logto's `/oidc/jwks` (the auto-derived
  `<issuer>/.well-known/jwks.json` 404s).

## VPS provisioning runbook (first-time setup)

`deploy/docker/compose.yml` ships `sklad` behind Caddy + Logto on a small VPS
(1 vCPU / 1 GB RAM is plenty for a single user). Follow these steps in order.

### 1. DNS

Point two A records (or AAAA + A pairs) at the VPS:

- `kb.<domain>` — MCP transport (Claude.ai Custom Connector hits this)
- `auth.<domain>` — Logto authorization server (browser flow)

ACME validation runs before Caddy can serve traffic, so the DNS records
**must** propagate before `docker compose up`. If they don't, Caddy
retries with backoff; on the first deploy that means burning rate-limit
quota at Let's Encrypt. Use the staging CA (commented in
`deploy/caddy/Caddyfile`) until you've confirmed DNS works.

### 2. Repository + volume layout

```sh
# On the VPS:
ssh root@<vps>
adduser --disabled-password know
su - know

git clone https://github.com/zebradil/sklad.git /srv/know/sklad
cd /srv/know/sklad/deploy/docker

# Clone the personal KB into the bind-mount path.
git clone git@github.com:<you>/know.git /srv/know/know-mount
mkdir -p /srv/know/state-mount

# Distroless nonroot UID owns both mounts.
sudo chown -R 65532:65532 /srv/know/know-mount /srv/know/state-mount
```

### 3. SSH deploy key for auto_push

```sh
ssh-keygen -t ed25519 -f /srv/know/state-mount/git-key -N ""
sudo chown 65532:65532 /srv/know/state-mount/git-key /srv/know/state-mount/git-key.pub
# Add the public half as a deploy key on the GitHub repo (write access).
cat /srv/know/state-mount/git-key.pub
# Trust github.com's host keys on first use. Pin both ed25519 and rsa so
# the StrictHostKeyChecking=yes setting in compose.yml's GIT_SSH_COMMAND
# matches whichever key type the server negotiates. Verify the
# fingerprints printed below against https://api.github.com/meta before
# trusting them — otherwise this is plain TOFU.
ssh-keyscan -t ed25519,rsa -H github.com >> /srv/know/state-mount/known_hosts
sudo chown 65532:65532 /srv/know/state-mount/known_hosts
```

### 4. Environment

```sh
cp .env.example .env   # if a sample lands in-repo; otherwise create it
$EDITOR .env
# Set:
#   KB_DOMAIN, AUTH_DOMAIN, ADMIN_EMAIL,
#   LOGTO_DB_PASSWORD (random ≥32 chars),
#   LOGTO_ENDPOINT=https://${AUTH_DOMAIN}
```

> **Nested-config env vars use `__` (double underscore) as separator.**
> The Figment loader is configured with `Env::prefixed("SKLAD_").split("__")`,
> so `SKLAD_GIT__AUTO_PUSH`, `SKLAD_OAUTH__ISSUER`, etc. map to the nested
> TOML keys. Single-underscore variants like `SKLAD_GIT_AUTO_PUSH` are
> **silently ignored** — double-check spelling when a config knob appears
> to have no effect.

> **Runtime image (`packages.x86_64-linux.image` in `flake.nix`) carries
> `git`, `openssh`, `wget`, `cacert`, `bash`, `coreutils` from nixpkgs.** Security fixes for them
> arrive through `flake.lock` updates (the weekly `flake-update.yml` workflow opens
> them as PRs); rebuild + redeploy after each one — the
> `oci.yml` workflow handles the rebuild (push to `main` and on `vX.Y.Z`
> tags), but stale running containers do not auto-update. Plan a redeploy
> cadence (e.g. monthly, plus immediate on critical CVEs).

### 5. Build the image

Build the image and load it into Docker as `sklad:nix` (needs Nix on an x86_64-linux host).
Build before `sklad init` below: `docker compose run` uses whatever `sklad:nix` is loaded, and
an older image writes older `.gitignore` patterns that the new server then rejects.

```sh
nix build .#image && ./result | docker load
```

### 6. Initialize the KB project

The server refuses to boot against a directory that is not a ready KB project — it must be a
git repo with a `.gitignore` covering the `.sklad.lock.*` / `.sklad.tmp.*` sidecar files the
write pipeline leaves behind — and it must carry a valid `.kb/framework.toml` (the kinds,
fields and task syntax); a missing or invalid definition stops startup with an error naming
that file. `sklad init` is idempotent and creates whatever is missing (then commits the
`.gitignore`). Run it once against the mount before bringing the stack up:

```sh
docker compose run --rm --entrypoint sklad sklad init --path /data/know
```

A freshly cloned KB that predates this tooling only gains the sidecar `.gitignore` entries and
any missing top-level dirs; existing content is untouched. If you skip this, `sklad` exits at
startup listing the unmet requirements.

### 7. Bring it up

```sh
docker compose up -d sklad logto-db logto caddy
docker compose logs -f caddy   # watch ACME issuance
```

### 8. First bearer token (bootstrap)

The OAuth path covers Claude.ai. Claude Code on a laptop still uses bearer
tokens — issue one inside the container:

```sh
docker compose run --rm --entrypoint sklad sklad token create \
  --name bootstrap --scopes kb:read,kb:write
# kbsk_… (capture this; it's printed once)
```

### 9. Configure Logto + Claude.ai

Open `https://auth.<domain>` in a browser; complete Logto's first-run
wizard. Create an API resource with identifier
`https://kb.<domain>/mcp` and scopes `kb:read`, `kb:write`, `kb:admin`.
Enable Dynamic Client Registration with an admin-gated registration
token (Logto admin console → Applications → DCR settings). In Claude.ai
add a Custom Connector pointing at `https://kb.<domain>/mcp`; the
browser completes the OAuth flow and the connector should list all 32
tools within a few seconds.

### 10. Verify

```sh
curl -s https://kb.<domain>/healthz                         # → ok
curl -s https://kb.<domain>/.well-known/oauth-protected-resource/mcp | jq .
```

In a Claude.ai conversation, run `kb_ping`, `kb_search "test"`, and
`inbox_capture` with a benign body. Verify the commit appeared on the git
remote within a few seconds (`git log -1 origin/main` from the KB
checkout).

## Upgrading from kb-mcp

Releases before the rename ran as `kb-mcp` and used `KBMCP_*` variables, `kb-mcp.toml`,
`kbmcp_*` metrics and `.kbmcp.lock.*` write locks. The old and new servers lock different
files, so never run both against the same KB checkout: concurrent writes would overwrite each
other. Cut over in this order:

1. Stop and remove the old container, before anything else. `docker compose up` does not
   remove the old `kb-mcp` service once the compose file no longer names it.

   ```sh
   docker stop kb-mcp && docker rm kb-mcp
   ```

2. Update this checkout, then rename every `KBMCP_` variable in `.env` and any override file
   to `SKLAD_`, and `kb-mcp.toml` to `sklad.toml` if you use one. The server ignores the old
   names and falls back to defaults.
3. Build and load the new image ([step 5](#5-build-the-image)).
4. Run `sklad init` against the mount ([step 6](#6-initialize-the-kb-project)) to add the
   `.sklad.*` patterns to the KB's `.gitignore`; the server refuses to start without them.
5. Start the stack, and restart Caddy so it picks up the new `sklad:8080` upstream:

   ```sh
   docker compose up -d sklad logto-db logto caddy
   docker compose restart caddy
   ```

6. Rename `kbmcp_` to `sklad_` in alert rules and dashboards.

## Common failures

### "knowledge base ... is not initialized"

Symptom: the `sklad` server exits at startup (container crash-loops) with
`knowledge base at <path> is not initialized:` followed by a list of unmet
requirements.

Cause: the KB directory is not a ready project — missing git repo or the
`.gitignore` sidecar patterns. The server validates readiness at boot and
refuses to `git init` silently.

Fix: run `sklad init` against the KB path
(`docker compose run --rm --entrypoint sklad sklad init --path /data/know`). Idempotent — safe to re-run.

### "stale index"

Symptom: `kb_search` doesn't find a file you just edited outside the
server. Cause: watcher debounce (250 ms) or watcher silent.

Fix: bounce the server, or wait — the watcher reconciles within
~250 ms of `fs::flush`. Persistent staleness implies the watcher thread
died; restart the server.

### "git unpushed"

Symptom: `kb_health` shows `kb_repo_dirty: true` /
`kb_repo_unpushed_commits > 0`.

Fix: `cd /data/know && git push`. The server doesn't push automatically.

### "watcher silent"

Symptom: file changes don't appear in `kb_search` even after several
seconds. Causes: (1) the watcher thread crashed (rare; logs as
`error="watcher channel closed"`) — fix by restarting; (2) the watcher is
disabled (`SKLAD_WATCH=false`) and the change was made out-of-band — see
below.

### File watcher toggle (`SKLAD_WATCH`)

The filesystem watcher rebuilds the index (and reloads `.kb/`) on changes
made *behind the server's back*. It is **on by default**
(`SKLAD_WATCH=true`). The write path already rebuilds the index after every
write, and startup builds it, so the watcher only earns its keep when something edits the KB
files out-of-band (Obsidian Sync, a `git pull` into the volume, manual
edits).

Set `SKLAD_WATCH=false` when this process has **exclusive ownership** of
the KB directory — e.g. a single-replica container where nothing else
writes the volume. This drops the recursive inotify watch and its
per-event wakeups entirely. Trade-off: out-of-band edits are not picked up
until the next write or a restart.

> **High idle CPU with the watcher on?** Some volume types (e.g. networked
> or attribute-noisy block storage) emit a steady stream of spurious
> filesystem notifications. The watcher skips files whose on-disk mtime
> already matches the index (`sklad_watcher_skipped_total` climbs while
> `sklad_index_entities` stays flat), so these are cheap — but on an
> exclusive-ownership deployment, prefer `SKLAD_WATCH=false` to avoid the
> wakeups altogether.

### "token revoked"

Symptom: client gets HTTP 401 with `WWW-Authenticate: Bearer`.

Fix: issue a fresh token via `sklad token create` and update the client.

### "Caddy stuck on ACME"

Symptom: `caddy` container logs `acme: error presenting token` or 503s
on first hit.

Fix: confirm `kb.<domain>` and `auth.<domain>` both resolve to the VPS's
public IP from a third-party network. The ACME HTTP-01 challenge needs
port 80 reachable. If you exhausted Let's Encrypt's rate limit, switch
to the staging CA (commented in the Caddyfile) until DNS settles.

### "auto_push failed: non-fast-forward"

Symptom: `kb_health.kb_repo_unpushed_commits` climbs; logs show
`auto_push failed … rejected`. Cause: Obsidian Sync (or a manual
edit) pushed to the same branch first.

Fix: `cd /srv/know/know-mount && git pull --rebase origin main && git push`.
By default the server does **not** auto-rebase: surfacing the conflict is
preferred over silent merges that might disturb hand-authored commits. To
have the server integrate remote commits itself, enable `git.auto_pull`
with `strategy = "rebase"` (see *Auto-pull* above); it rebases non-
conflicting divergence automatically and only surfaces true conflicts
(`sklad_git_pull_conflicts_total`, `kb_repo_behind_remote=1`) for manual
resolution.

### "JWKS fetch failed"

Symptom: every Claude.ai call returns 401 with
`code=unknown_token`; logs show `fetching JWKS: …`.

Fix: confirm `auth.<domain>` is reachable from the `sklad` container
on the compose network (`docker compose exec sklad curl
https://auth.<domain>/oidc/.well-known/jwks.json`). When Logto restarts
keys may rotate — wait for `SKLAD_OAUTH__JWKS_REFRESH_SECONDS` (default
15 min) or `docker compose restart sklad`.

## Audit-log verification

The schema above is the contract. After any code change that touches
`crates/tools/src/lib.rs::call_tool` or the write pipeline's tracing
output, re-verify the fields against this doc.
