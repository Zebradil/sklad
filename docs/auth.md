# Authentication

Today's deploy uses **bearer tokens** managed by the `kb-mcp` CLI. OAuth 2.1
support is planned in sub-plan 09 (`plans/09-deploy-and-oauth.md`).

## Token format

```
kbsk_<8-char-id>_<base64url-no-pad-32-random-bytes>
```

- The `kbsk_` prefix marks it as a kb-mcp secret key.
- The 8-char id is stored in plaintext in the DB and used for O(1) lookup.
- The 32-byte secret is hashed with Argon2id (`Argon2::default()` params:
  m=19 MiB, t=2, p=1) and the hash is stored. The plaintext is never logged.

## CLI

The `kb-mcp` binary manages tokens:

```sh
# Create a token. Plaintext is printed once — capture it now.
kb-mcp token create --name laptop --scopes kb:read,kb:write
# kbsk_a1b2c3d4_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA

# List tokens (no secrets).
kb-mcp token list

# Revoke a token by id (the 8-char part).
kb-mcp token revoke a1b2c3d4
```

The DB lives at `state/auth.sqlite` by default (`KBMCP_AUTH_DB_PATH` overrides).

## Scopes

| Scope      | String     | What it allows                             |
|------------|------------|--------------------------------------------|
| `KbRead`   | `kb:read`  | Read tools (`kb.search`, `kb.list`, …).    |
| `KbWrite`  | `kb:write` | Mutating tools (`tasks.create`, …).        |
| `KbAdmin`  | `kb:admin` | Admin tools (`kb.health`).                 |

Scopes are stored as space-separated strings: `"kb:read kb:write"`. A token
with `kb:write` does **not** implicitly have `kb:read` — grant both if you
want a token that can both read and write.

## Wire protocol

```http
POST /mcp HTTP/1.1
Authorization: Bearer kbsk_a1b2c3d4_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA
Mcp-Session-Id: …
Content-Type: application/json
```

Failure modes:

- Missing / malformed / unknown / revoked token → HTTP 401 with
  `WWW-Authenticate: Bearer realm="kb-mcp"`.
- Authenticated but the token lacks the required scope → JSON-RPC error
  `-32001` (`forbidden: tool X requires scope Y`).

## OAuth 2.1 (sub-plan 09)

> **TODO:** filled in by sub-plan 09. The plan expands the auth layer to
> accept either a bearer token (today) or an OAuth 2.1 access token issued
> by Caddy + an identity provider. The `www_authenticate_value()` helper
> in `crates/server/src/auth_layer.rs` is the extension point.
