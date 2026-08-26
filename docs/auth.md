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
| `KbRead`   | `kb:read`  | Read tools (`kb_search`, `kb_list`, …).    |
| `KbWrite`  | `kb:write` | Mutating tools (`tasks_create`, …).        |
| `KbAdmin`  | `kb:admin` | Admin tools (`kb_health`).                 |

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

## OAuth 2.1 (Claude.ai Custom Connector)

Public deployments (`https://kb.<domain>/mcp`) need an authorization server
that browsers can reach so Claude.ai can complete the
authorization-code-with-PKCE flow. kb-mcp acts as a **Resource Server**
per RFC 9728 and the MCP authentication spec — it does not mint tokens
itself, it validates JWTs minted by an external IdP. Bearer tokens (`kbsk_…`)
keep working in parallel so Claude Code over SSH/loopback is unaffected.

**Chosen IdP for the reference deploy: [Logto](https://logto.io)**, run as a
container in the same compose stack. Logto supports OAuth 2.1, PKCE, and
Dynamic Client Registration (RFC 7591) with admin-gated registration
tokens, which is exactly what Claude.ai's Custom Connector flow expects.
Authentik is a drop-in alternative; hosted Auth0 works if self-hosting is
too heavy.

### Discovery

```
GET https://kb.<domain>/.well-known/oauth-protected-resource/mcp
```

RFC 9728 §3.1 inserts the resource's path after the well-known
segment. The host-root URL (no `/mcp` suffix) is served too, for clients
that cached it before the path-inserted form existed.

Returns RFC 9728 metadata:

```json
{
  "resource": "https://kb.<domain>/mcp",
  "authorization_servers": ["https://auth.<domain>/oidc"],
  "bearer_methods_supported": ["header"],
  "scopes_supported": ["kb:read", "kb:write", "kb:admin"],
  "resource_documentation": "https://kb.<domain>/docs/auth"
}
```

Claude.ai reads this document, hops to the authorization-server's own
`/.well-known/openid-configuration` (or `oauth-authorization-server`),
performs Dynamic Client Registration if it doesn't already have a client
record, then runs the authorization-code-with-PKCE flow against the AS.
The resulting access token is presented to `/mcp` as
`Authorization: Bearer <jwt>`.

### Token validation

For each request, kb-mcp:

1. Dispatches by prefix: tokens starting with `kbsk_` hit the bearer
   store; everything else is treated as a JWT.
2. Reads the `kid` from the JWT header, looks it up in the cached JWKS,
   and refreshes the cache (`KBMCP_OAUTH__JWKS_REFRESH_SECONDS`, default
   900s) if the key is unknown.
3. Verifies the signature and enforces:
   - signing alg in {RS256, RS384, RS512, PS256, PS384, PS512, ES256,
     ES384, EdDSA} — every asymmetric alg `jsonwebtoken` supports. The
     accepted alg is pinned per `kid` from the JWKS, so an attacker
     cannot downgrade an RS-bound key to HS256.
   - `iss` matches `KBMCP_OAUTH__ISSUER`
   - `aud` contains `KBMCP_OAUTH__AUDIENCE` (the canonical MCP URL, e.g.
     `https://kb.<domain>/mcp`)
   - `exp` is in the future and `nbf` is in the past (10s leeway)
4. Parses `scope` (space-separated, per RFC 8693) into the same
   `Scopes` type used by bearer tokens. The same per-tool scope mapping
   from `kb:read`/`kb:write`/`kb:admin` applies.

### Configuration

Set in `kb-mcp.toml` or via env vars (figment uses `__` as the nesting
separator):

```toml
[oauth]
enabled = true
issuer  = "https://auth.example.com/oidc"
audience = "https://kb.example.com/mcp"
# Defaults: jwks_uri = "<issuer>/.well-known/jwks.json"
#           resource_metadata_url = "https://kb.example.com/.well-known/oauth-protected-resource/mcp"
```

Or:

```
KBMCP_OAUTH__ENABLED=true
KBMCP_OAUTH__ISSUER=https://auth.example.com/oidc
KBMCP_OAUTH__AUDIENCE=https://kb.example.com/mcp
```

### 401 behavior

When the JWT path rejects a request, kb-mcp emits:

```
WWW-Authenticate: Bearer realm="kb-mcp",
  resource_metadata="https://kb.<domain>/.well-known/oauth-protected-resource/mcp"
```

This lets a fresh MCP client discover the AS on a cold start. Bearer-only
deployments (no `oauth` section configured) keep the original
`Bearer realm="kb-mcp"` value for backward compatibility.

### Failure modes

| Symptom                                | Likely cause                                                                 |
|----------------------------------------|------------------------------------------------------------------------------|
| `unknown_token` on a fresh JWT         | `kid` not in JWKS or signature invalid — check AS rotated its keys.          |
| `unknown_token` after AS reconfigured  | `iss` or `aud` claim no longer matches; re-mint token or fix config.        |
| Claude.ai loops on the consent screen  | AS rejected DCR; mint a client manually and bypass DCR for this connector.  |
| 401 with no `resource_metadata` param  | `oauth.enabled=false` — switch to OAuth or use a bearer `kbsk_…` token.     |

### Revocation contrast

Bearer tokens are revoked instantly via the CLI (`kb-mcp token revoke …`)
because every request hashes against the store. JWTs are **not revocable
mid-flight** — kb-mcp does no introspection round-trip on the hot path.
Rely on short access-token lifetimes (~1h) plus refresh-token rotation in
the AS instead. If you need immediate revocation for a specific user,
disable the user in the AS *and* wait out the access-token TTL.
