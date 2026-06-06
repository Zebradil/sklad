# Multi-tenant know-mcp — design TODO

> Status: **research / not started.** High-level design only. No code planning yet.
> Captures the conclusions from the Layer-4 hosting + IdP discussion so they
> are not lost. Revisit before committing to a shared deployment.

## Goal

Turn know-mcp from a single-KB personal server into a shared service where:

- **Anyone can register** with a social account (GitHub first; ideally also
  Google / generic OIDC so contributors aren't forced onto one provider).
- **Each user points the service at their own KB repository.** GitHub-hosted
  initially; ideally any git host (GitLab, Gitea, self-hosted) later.
- A user may eventually have **several KBs**.
- Each user reaches their KB(s) through Claude.ai (web/mobile) as a Custom
  Connector, and/or Claude Code with a bearer token.

Preference: **go as simple as the requirement allows.** A full account-portal
website is acceptable if strictly needed, but not if a leaner design covers
the same ground.

## Where we are today (hard constraints from the current code)

These are the facts the design must change, established from the code:

- `Config.kb_path: PathBuf` — **one KB path per process.** One running server
  serves exactly one git repo.
- Token record = `{id, name, scopes}` (`crates/auth/src/store.rs`). **No
  user→repo mapping.** Auth gates *what* (`kb:read` / `kb:write` / `kb:admin`),
  never *whose* KB.
- Two parallel auth paths already exist:
  - **Bearer** (`kbsk_…`) — minted by `kb-mcp token create`, no IdP. Used by
    Claude Code / curl.
  - **OAuth/JWT** — kb-mcp is only a *Resource Server* (RFC 9728): it
    validates JWTs against a JWKS, never mints them. Required because
    **Claude.ai's Custom Connector mandates OAuth 2.1 + Dynamic Client
    Registration** — it refuses bearer tokens.

Consequence: **auth ≠ tenancy.** Accepting a second user's JWT today would
let them read/write *the operator's* KB. Multi-tenancy is an unbuilt feature,
not a config flag.

## The two structural options

### Option A — Instance-per-user (process isolation)

One know-mcp process/container per user (or per KB): each with its own
`KBMCP_KB_PATH`, git remote, index DB, lock files, and its own
audience/subdomain (e.g. `alice-kb.<domain>/mcp`).

- **Pros:** near-zero code change; isolation is a hard process/FS boundary;
  a bug in one tenant can't touch another's data; per-tenant resource limits
  for free.
- **Cons:** orchestration burden grows with users (provisioning, routing,
  cert/subdomain per tenant, lifecycle); wasteful at scale; still needs a
  control plane to map user → instance and to provision new ones.
- **Good fit for:** a handful of trusted users; an early shared beta.

### Option B — True multi-tenancy (one process, many KBs)

One process maps an authenticated identity (JWT `sub` / a tenant claim) → that
tenant's KB path at request time.

- **Pros:** scales to many users cheaply; one deployment to operate.
- **Cons:** real engineering. Every assumption that "there is one KB" must be
  revisited:
  - per-tenant repo checkout + git remote + credentials
  - per-tenant search index (today one `index.sqlite`)
  - per-tenant write lock / concurrency (today global)
  - blast radius: one bug can cross tenant boundaries → data leak
  - resource fairness (one tenant's huge repo / hot loop starving others)
  - per-tenant config (auto_push, branch, policy rules)

**The IdP does not solve isolation in either option.** It supplies accounts,
social login, and JWTs. Whose-KB-is-whose is solved by Option A (separate
processes) or Option B (new code). Don't conflate the two.

## What the IdP must provide

Regardless of A or B, a shared service needs an authorization server that:

- supports **social login** (GitHub at minimum; pluggable OIDC/social for
  Google etc.),
- self-service **user sign-up**,
- **OAuth 2.1 + PKCE + Dynamic Client Registration** (Claude.ai requirement),
- issues JWTs carrying a stable per-user identity claim the service can map to
  a tenant.

Candidates: **Logto** (self-host; the reference deploy already wires it;
supports social + DCR), Authentik (heavier, self-host), Auth0 (hosted, free
tier, least ops). Choice is orthogonal to A vs B.

## The "configure your own KB repo" problem

This is the part with the most open design surface. A user supplying *their
own* git repository means the service must, per tenant:

1. **Learn the repo URL** (and which branch).
2. **Obtain write credentials** to it. Options:
   - **GitHub App** (recommended for GitHub): user installs the App on their
     repo, grants scoped write; the service gets short-lived installation
     tokens. No long-lived PAT/SSH key handling, revocable by the user,
     per-repo least privilege. This is the clean path and a strong reason to
     start GitHub-only.
   - **User-supplied deploy key / PAT:** simpler to build, worse security
     (long-lived secret custody), and a poor multi-host story.
3. **Validate + initialize** the repo (`kb-mcp init` equivalent: required
   dirs, `.gitignore` sidecars) before first serve.
4. **Store** the mapping {user → repo(s) → credential → audience/instance}.

"Any git host" generalizes step 2 to per-host credential mechanisms (GitHub
App, GitLab equivalent, generic SSH deploy key). Strongly suggest **GitHub
App, single host, first** — it removes long-lived secret storage and matches
where the KBs already live.

## Does it need a website?

A control plane *of some form* is unavoidable once users self-configure repos
— something must capture the repo URL, run the GitHub App install/OAuth, store
the mapping, and (Option A) trigger provisioning. Leanest-to-richest:

1. **Minimal:** lean on the IdP's own UI for sign-up/login; add one small
   "connect your repo" page (GitHub App install callback + a form) that writes
   the tenant mapping. No general-purpose portal.
2. **Medium:** the above plus a settings page to manage multiple KBs, rotate
   credentials, see sync/health status.
3. **Full portal:** accounts, billing, org/team sharing, audit UI.

Recommendation: **start at (1).** Multiple-KBs-per-user and a richer portal
are explicitly "nice to have" — defer until a single-KB-per-user shared
service actually works end to end.

## Suggested phasing (high level)

1. **Personal claude.ai** (no multi-tenancy): single KB + minimal IdP, one
   account. Validates the whole OAuth/DCR/TLS/auto_push path. *(This is Layer 4
   of the test plan.)*
2. **Shared beta via Option A:** instance-per-user, GitHub App for repo write,
   IdP social login, a minimal "connect your repo" page + a provisioning hook.
   Few trusted users.
3. **Evaluate Option B** only if instance-per-user becomes the bottleneck —
   then design per-tenant index/lock/repo/config inside one process.

## Open questions

- A or B as the target end state? (A is the obvious on-ramp regardless.)
- GitHub-only via GitHub App first, or pay the generality cost up front?
- One KB per user for v1 of the shared service, or multi-KB from the start?
- Self-host the IdP (Logto) or use hosted (Auth0) to cut ops?
- Hosting platform for the multi-tenant service (ties back to the Layer-4
  homelab-k3s vs VPS discussion).
