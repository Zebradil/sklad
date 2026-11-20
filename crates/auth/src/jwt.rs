//! OAuth 2.1 Resource-Server JWT validation.
//!
//! Verifies access tokens minted by an external authorization server
//! (Logto / Authentik / hosted Auth0) against the AS's JWKS endpoint.
//! Enforces `iss`, `aud`, `exp` and parses `scope` into the same
//! [`TokenIdentity`] shape used by the bearer-token path so that
//! downstream tool dispatch is auth-method agnostic.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use jsonwebtoken::errors::ErrorKind as JwtErrorKind;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, RwLock};

use crate::error::AuthError;
use crate::scope::{Scope, Scopes};
use crate::token::TokenIdentity;

/// Public OAuth resource-server configuration, threaded into the auth layer.
#[derive(Debug, Clone)]
pub struct OauthConfig {
    /// Expected `iss` claim — the authorization-server issuer URL.
    pub issuer: String,
    /// Expected `aud` claim — the canonical URL of this resource (e.g.
    /// `https://kb.<domain>/mcp`). Per RFC 8707 the AS issues access
    /// tokens scoped to this resource.
    pub audience: String,
    /// JWKS endpoint URL.
    pub jwks_uri: String,
    /// How long to cache a JWKS document before refresh. Note: a cached key
    /// is served for up to this interval even if the AS rotates its signing
    /// key mid-window, so set this to the shortest value your AS rotation
    /// SLA tolerates (Logto/Authentik default rotation is days; 900s is
    /// safe).
    pub jwks_refresh: Duration,
}

#[derive(Debug, Deserialize)]
struct Jwks {
    keys: Vec<Jwk>,
}

#[derive(Debug, Deserialize, Clone)]
struct Jwk {
    kid: String,
    /// Key type. Required to fail closed on a JWK that omits both RSA (`n`,
    /// `e`) and EC (`x`, `y`) material — without this gate a `{kty: "oct"}`
    /// (HMAC) JWK would slip past the alg switch and the per-material
    /// fallbacks below would simply log + skip, hiding the misconfiguration.
    kty: String,
    #[serde(default)]
    alg: Option<String>,
    // RSA
    n: Option<String>,
    e: Option<String>,
    // EC (P-256 / P-384)
    crv: Option<String>,
    x: Option<String>,
    y: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Claims {
    #[serde(default)]
    sub: Option<String>,
    #[serde(default)]
    jti: Option<String>,
    /// Space-separated scope string per RFC 8693 §4.2 / RFC 9068 §2.2.3
    /// (Logto, Authentik, Keycloak follow this).
    #[serde(default)]
    scope: Option<String>,
    /// Array-of-strings scope claim emitted by some authorization servers
    /// (Authelia, Azure AD) instead of — or alongside — the space-delimited
    /// `scope`. Both are merged so the resource server accepts either shape.
    #[serde(default)]
    scp: Option<Vec<String>>,
}

#[derive(Clone)]
struct CachedKey {
    key: Arc<DecodingKey>,
    alg: Algorithm,
}

/// Hard cap on JWKS body size. Defense against a malicious or compromised
/// AS sending a multi-GB document that would pin memory before parse.
/// Real-world JWKS docs are <10 KB; 1 MiB leaves headroom for rotation
/// windows with many overlapping keys.
const JWKS_MAX_BYTES: usize = 1024 * 1024;

/// Cooldown between JWKS refresh attempts triggered by unknown-`kid`
/// misses. Without this an attacker spraying random `kid`s would trigger
/// continuous JWKS fetches (single-flight serializes them but does not
/// throttle). Independent of `jwks_refresh` which governs the steady-state
/// cache lifetime.
const UNKNOWN_KID_COOLDOWN: Duration = Duration::from_secs(30);

/// Minimum interval between JWKS fetch attempts when the cache is still
/// empty (startup AS outage). The empty-cache branch in `lookup_or_cooldown`
/// must bypass the longer `UNKNOWN_KID_COOLDOWN` so a transient AS blip
/// does not lock the server out for 30s — but without *some* gate, a burst
/// of N concurrent requests during a sustained outage serializes through
/// `refresh_lock` into N back-to-back JWKS fetches at the full 10s HTTP
/// timeout each. 5s lets recovery probe quickly while bounding the worst
/// case to ~2 in-flight fetches per 10s window.
const EMPTY_CACHE_REFRESH_MIN: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct JwksCache {
    cfg: OauthConfig,
    http: reqwest::Client,
    state: Arc<RwLock<CacheState>>,
    /// Single-flight guard so a flood of requests with an unknown `kid`
    /// only fires one JWKS refresh at a time. Held across `refresh()`.
    refresh_lock: Arc<Mutex<()>>,
}

struct CacheState {
    keys: HashMap<String, CachedKey>,
    fetched_at: Option<Instant>,
    /// Last time `refresh()` was invoked (success or failure). Used to
    /// enforce `UNKNOWN_KID_COOLDOWN` so an unknown-kid storm cannot
    /// translate into a JWKS fetch storm.
    last_refresh_attempt: Option<Instant>,
}

impl JwksCache {
    pub fn new(cfg: OauthConfig) -> Result<Self, AuthError> {
        // 10s budget: a cold or geographically distant AS can spend a few
        // seconds on TLS + first JWKS round-trip; 5s was too tight and
        // caused flaky auth on key rotation. Still bounded so a hung AS
        // does not lock a request thread for the global request timeout.
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| AuthError::Internal(format!("building JWKS http client: {e}")))?;
        Ok(Self {
            cfg,
            http,
            state: Arc::new(RwLock::new(CacheState {
                keys: HashMap::new(),
                fetched_at: None,
                last_refresh_attempt: None,
            })),
            refresh_lock: Arc::new(Mutex::new(())),
        })
    }

    pub fn config(&self) -> &OauthConfig {
        &self.cfg
    }

    /// Fetch the JWKS (force-refresh) and replace cached keys. Always
    /// records `last_refresh_attempt` so the unknown-kid cooldown counts
    /// failures too (a busted AS must not pull us into a tight retry loop).
    /// The cooldown is conditionally bypassed in `get_or_refresh` when the
    /// cache is still empty, so a startup-time AS outage cannot indefinitely
    /// block verification.
    async fn refresh(&self) -> Result<(), AuthError> {
        // `refresh_inner` stamps `last_refresh_attempt` under the same write
        // lock for both success and failure, so a concurrent reader can
        // never observe `fetched_at` from a prior success paired with a
        // stale `last_refresh_attempt` — which would have masked the
        // stale-age fallback for one window.
        let result = self.refresh_inner().await;
        match &result {
            Ok(()) => {
                metrics::counter!("kbmcp_jwks_refresh_total", "result" => "ok").increment(1);
            }
            Err(_) => {
                metrics::counter!("kbmcp_jwks_refresh_total", "result" => "fail").increment(1);
            }
        }
        result
    }

    async fn refresh_inner(&self) -> Result<(), AuthError> {
        let result = self.refresh_inner_fetch().await;
        // Stamp the attempt timestamp under the same write lock for both
        // success (paired with new keys + `fetched_at`) and failure (so the
        // unknown-kid cooldown counts this attempt). A separate-lock write
        // for the failure case would leave a window where readers see
        // stale `last_refresh_attempt < fetched_at` and skip the
        // stale-age fallback.
        let mut state = self.state.write().await;
        let now = Instant::now();
        state.last_refresh_attempt = Some(now);
        match result {
            Ok(new_keys) => {
                state.keys = new_keys;
                state.fetched_at = Some(now);
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    async fn refresh_inner_fetch(&self) -> Result<HashMap<String, CachedKey>, AuthError> {
        let resp = self
            .http
            .get(&self.cfg.jwks_uri)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| AuthError::Internal(format!("fetching JWKS: {e}")))?;
        // Pre-check Content-Length; reject before draining bytes.
        if let Some(len) = resp.content_length()
            && len as usize > JWKS_MAX_BYTES
        {
            return Err(AuthError::Internal(format!(
                "JWKS body too large: {len} > {JWKS_MAX_BYTES}"
            )));
        }
        // Stream the body so a chunked-encoded response (no Content-Length)
        // cannot OOM the process by sending many GB before the post-fetch
        // size check. Abort the read as soon as the running total crosses
        // the cap.
        let mut stream = resp.bytes_stream();
        let mut buf: Vec<u8> = Vec::with_capacity(8 * 1024);
        use futures_util::StreamExt;
        while let Some(chunk) = stream.next().await {
            let chunk =
                chunk.map_err(|e| AuthError::Internal(format!("reading JWKS body: {e}")))?;
            if buf.len() + chunk.len() > JWKS_MAX_BYTES {
                return Err(AuthError::Internal(format!(
                    "JWKS body exceeded {JWKS_MAX_BYTES} bytes mid-stream"
                )));
            }
            buf.extend_from_slice(&chunk);
        }
        let body: Jwks = serde_json::from_slice(&buf)
            .map_err(|e| AuthError::Internal(format!("parsing JWKS: {e}")))?;

        let mut new_keys: HashMap<String, CachedKey> = HashMap::new();
        for jwk in body.keys {
            let kid = jwk.kid.clone();
            // Reject non-asymmetric key types up front. `oct` (HMAC) JWKs
            // cannot verify the RS*/PS*/ES* signatures we accept and must
            // not be loaded — otherwise an AS with a stray symmetric JWK
            // would have it silently dropped only by the per-material
            // fallback below, with no operator-visible reason.
            // `OKP` covers Ed25519/EdDSA (Authentik + Auth0 can mint these).
            if jwk.kty != "RSA" && jwk.kty != "EC" && jwk.kty != "OKP" {
                tracing::warn!(kid = %kid, kty = %jwk.kty, "skipping JWK: unsupported kty");
                continue;
            }
            let alg = match jwk.alg.as_deref() {
                Some("RS256") => Algorithm::RS256,
                Some("RS384") => Algorithm::RS384,
                Some("RS512") => Algorithm::RS512,
                Some("PS256") => Algorithm::PS256,
                Some("PS384") => Algorithm::PS384,
                Some("PS512") => Algorithm::PS512,
                Some("ES256") => Algorithm::ES256,
                Some("ES384") => Algorithm::ES384,
                Some("EdDSA") => Algorithm::EdDSA,
                Some(other) => {
                    // WARN, not DEBUG: an AS quietly rotating to an
                    // unsupported alg would otherwise be invisible in
                    // typical prod log levels and surface as silent 401s.
                    tracing::warn!(kid = %kid, alg = %other, "skipping unsupported JWK alg");
                    continue;
                }
                // No `alg` on the JWK: refuse to guess. Logto/Authentik/Auth0
                // all emit `alg`; an `alg`-less JWK either belongs to a
                // misconfigured AS or to a key type we should not be binding
                // to a default signature algorithm. Failing closed surfaces
                // the misconfiguration in logs instead of silently accepting
                // RS256 (and rejecting PS-signed tokens later with no clue).
                None => {
                    // WARN, not DEBUG: an AS that rotates to a JWK with no
                    // `alg` would otherwise silently disappear from the cache
                    // and surface as 401s with no operator-visible cause.
                    tracing::warn!(kid = %kid, "skipping JWK with no alg");
                    continue;
                }
            };
            // EdDSA (Ed25519) JWK shape: kty=OKP, crv=Ed25519, x present, no y.
            // Handle it before the EC branch so the (Some(x), None) shape
            // isn't misrouted into the curve-mismatch logic.
            if alg == Algorithm::EdDSA {
                let Some(x) = jwk.x.as_deref() else {
                    tracing::warn!(kid = %kid, "skipping EdDSA JWK with no x");
                    continue;
                };
                if jwk.crv.as_deref() != Some("Ed25519") {
                    tracing::warn!(
                        kid = %kid,
                        crv = ?jwk.crv,
                        "skipping EdDSA JWK: only crv=Ed25519 supported",
                    );
                    continue;
                }
                let key = DecodingKey::from_ed_components(x)
                    .map_err(|e| AuthError::Internal(format!("invalid Ed25519 JWK {kid}: {e}")))?;
                new_keys.insert(
                    kid,
                    CachedKey {
                        key: Arc::new(key),
                        alg,
                    },
                );
                continue;
            }
            let key = match (
                jwk.n.as_deref(),
                jwk.e.as_deref(),
                jwk.x.as_deref(),
                jwk.y.as_deref(),
            ) {
                (Some(n), Some(e), _, _) => DecodingKey::from_rsa_components(n, e)
                    .map_err(|e| AuthError::Internal(format!("invalid RSA JWK {kid}: {e}")))?,
                (_, _, Some(x), Some(y)) => {
                    // Reject curve/alg mismatch. `DecodingKey::from_ec_components`
                    // does not take a curve parameter, so without this check
                    // a P-384 JWK paired with `alg=ES256` (or vice-versa)
                    // would be loaded and could verify against the wrong
                    // algorithm.
                    let expected_crv = match alg {
                        Algorithm::ES256 => "P-256",
                        Algorithm::ES384 => "P-384",
                        _ => "",
                    };
                    match jwk.crv.as_deref() {
                        Some(c) if c == expected_crv => {}
                        other => {
                            tracing::debug!(
                                kid = %kid,
                                crv = ?other,
                                expected = %expected_crv,
                                "skipping EC JWK: curve does not match alg",
                            );
                            continue;
                        }
                    }
                    DecodingKey::from_ec_components(x, y)
                        .map_err(|e| AuthError::Internal(format!("invalid EC JWK {kid}: {e}")))?
                }
                _ => {
                    tracing::debug!(kid = %kid, "skipping JWK with missing key material");
                    continue;
                }
            };
            new_keys.insert(
                kid,
                CachedKey {
                    key: Arc::new(key),
                    alg,
                },
            );
        }

        Ok(new_keys)
    }

    /// Verify a JWT bearer token. Refreshes JWKS on unknown `kid`.
    pub async fn verify(&self, token: &str) -> Result<TokenIdentity, AuthError> {
        let header = decode_header(token).map_err(|_| AuthError::Malformed)?;
        let kid = header.kid.ok_or(AuthError::Malformed)?;

        let cached = self.get_or_refresh(&kid).await?;

        let mut validation = Validation::new(cached.alg);
        validation.set_issuer(&[self.cfg.issuer.as_str()]);
        validation.set_audience(&[self.cfg.audience.as_str()]);
        // `validate_exp` defaults to true; also enforce `nbf` so a token
        // issued with a future `nbf` cannot be replayed early.
        validation.validate_nbf = true;
        // 10s covers typical NTP drift between AS and RS. RFC 7519 allows
        // "a few minutes" but with both ends running NTP, a wider window
        // is mostly extra replay surface on stolen tokens.
        validation.leeway = 10;

        // `Validation` above already enforces `iss`, `aud`, and `exp`; we
        // only need the parsed claims to derive the per-token identity.
        // Map jsonwebtoken's `ErrorKind` to specific `AuthError` variants
        // so the WWW-Authenticate `error=` parameter and logs distinguish
        // expired/wrong-iss/wrong-aud from a generic "unknown token".
        let data = decode::<Claims>(token, &cached.key, &validation).map_err(|e| {
            tracing::debug!(kid = %kid, error = %e, "jwt verification failed");
            match e.kind() {
                JwtErrorKind::ExpiredSignature => AuthError::Expired,
                JwtErrorKind::InvalidIssuer => AuthError::InvalidIssuer,
                JwtErrorKind::InvalidAudience => AuthError::InvalidAudience,
                JwtErrorKind::InvalidSignature => AuthError::InvalidSignature,
                JwtErrorKind::InvalidToken
                | JwtErrorKind::Base64(_)
                | JwtErrorKind::Json(_)
                | JwtErrorKind::Utf8(_) => AuthError::Malformed,
                _ => AuthError::Unknown,
            }
        })?;
        let claims = data.claims;

        let scopes = scopes_from_claims(claims.scope.as_deref(), claims.scp.as_deref());

        // Stable per-token identifier: prefer `jti` (per-token), fall back
        // to `sub` (per-subject). When neither is present, derive a stable
        // id by hashing the token string — never collapse all unidentified
        // tokens onto one literal, which would corrupt audit logs and any
        // per-token metric/rate-limit downstream.
        let token_id = match (claims.jti.as_ref(), claims.sub.as_ref()) {
            (Some(jti), _) => jti.clone(),
            (None, Some(sub)) => sub.clone(),
            (None, None) => fallback_token_id(token),
        };
        // Audit-log display name. Prefer `sub`; otherwise reuse the
        // computed `token_id` so distinct callers without `sub` do not
        // collapse onto a single "oauth" literal in the audit trail.
        let token_name = claims.sub.clone().unwrap_or_else(|| token_id.clone());

        Ok(TokenIdentity {
            token_id,
            token_name,
            scopes,
        })
    }

    async fn get_or_refresh(&self, kid: &str) -> Result<CachedKey, AuthError> {
        if let Some(result) = self.lookup_or_cooldown(kid).await {
            return result;
        }
        // Single-flight: serialize JWKS refreshes so a burst of requests
        // with an unknown `kid` triggers exactly one upstream fetch. After
        // we hold the lock, re-check the cache — another task may have
        // refreshed it while we were waiting.
        let _guard = self.refresh_lock.lock().await;
        if let Some(result) = self.lookup_or_cooldown(kid).await {
            return result;
        }
        match self.refresh().await {
            Ok(()) => {
                let state = self.state.read().await;
                state.keys.get(kid).cloned().ok_or(AuthError::Unknown)
            }
            Err(refresh_err) => {
                // Stale-key fallback: an AS outage must not break tokens
                // whose `kid` was already in the cache. Serve the stale key
                // and bump a counter so an operator can alert on prolonged
                // degraded operation. Unknown kids still propagate the
                // refresh error so callers see why discovery failed.
                let state = self.state.read().await;
                if let Some(k) = state.keys.get(kid).cloned() {
                    metrics::counter!(
                        "kbmcp_jwks_stale_served_total",
                        "reason" => "refresh_failed",
                    )
                    .increment(1);
                    tracing::warn!(
                        kid = %kid,
                        error = %refresh_err,
                        "JWKS refresh failed; serving stale cached key",
                    );
                    Ok(k)
                } else {
                    Err(refresh_err)
                }
            }
        }
    }

    /// Single source of truth for the read-lock branch: returns
    /// `Some(Ok(key))` on cache hit within the refresh window,
    /// `Some(Err(Unknown))` when negative-cache cooldown applies, and
    /// `None` to signal "the caller must refresh".
    async fn lookup_or_cooldown(&self, kid: &str) -> Option<Result<CachedKey, AuthError>> {
        let state = self.state.read().await;
        if let Some(k) = state.keys.get(kid)
            && let Some(at) = state.fetched_at
        {
            if at.elapsed() < self.cfg.jwks_refresh {
                return Some(Ok(k.clone()));
            }
            // Stale-age cooldown: the cache window has elapsed, but if
            // the most recent refresh attempt was a failure (i.e.
            // `last_refresh_attempt > fetched_at`) and still within
            // `UNKNOWN_KID_COOLDOWN`, serve the stale cached key
            // instead of paying another 10s HTTP timeout per request
            // while the AS is down. A successful refresh advances
            // `fetched_at` in lockstep with `last_refresh_attempt`,
            // so this branch only fires after at least one failure.
            if let Some(attempt) = state.last_refresh_attempt
                && attempt > at
                && attempt.elapsed() < UNKNOWN_KID_COOLDOWN
            {
                metrics::counter!(
                    "kbmcp_jwks_stale_served_total",
                    "reason" => "cooldown",
                )
                .increment(1);
                return Some(Ok(k.clone()));
            }
        }
        // Negative cache: if we just attempted a refresh and the kid is
        // still missing, reject without a new upstream fetch. Bypass when
        // the cache is empty so a startup-time AS outage cannot lock the
        // server out for the full cooldown window — but still apply the
        // shorter `EMPTY_CACHE_REFRESH_MIN` gate so a request burst during
        // a sustained outage cannot stack into back-to-back 10s fetches.
        if let Some(at) = state.last_refresh_attempt {
            let elapsed = at.elapsed();
            if state.keys.is_empty() {
                if elapsed < EMPTY_CACHE_REFRESH_MIN {
                    return Some(Err(AuthError::Unknown));
                }
            } else if elapsed < UNKNOWN_KID_COOLDOWN {
                // `state.keys.get(kid)` above already confirmed the miss; if
                // we reach here, the kid is absent and within the cooldown.
                return Some(Err(AuthError::Unknown));
            }
        }
        None
    }
}

/// Stable per-token id when the JWT carries neither `jti` nor `sub`.
/// SHA-256 truncated to 16 hex chars — enough to keep audit logs distinct
/// without echoing the bearer token into logs.
fn fallback_token_id(token: &str) -> String {
    const HEX_CHARS: usize = FALLBACK_TOKEN_HEX_BYTES * 2;
    let digest = Sha256::digest(token.as_bytes());
    let mut out = String::with_capacity(FALLBACK_TOKEN_PREFIX.len() + HEX_CHARS);
    out.push_str(FALLBACK_TOKEN_PREFIX);
    for b in digest.iter().take(FALLBACK_TOKEN_HEX_BYTES) {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    debug_assert_eq!(out.len(), FALLBACK_TOKEN_PREFIX.len() + HEX_CHARS);
    out
}

const FALLBACK_TOKEN_PREFIX: &str = "oauth:";
const FALLBACK_TOKEN_HEX_BYTES: usize = 8;

/// Merge the two scope claim shapes an access token may carry into one
/// [`Scopes`]. RFC 9068 §2.2.3 specifies the space-delimited `scope` string
/// (Logto, Authentik, Keycloak), but Authelia and Azure AD instead emit an
/// `scp` array. Accept either — or both — so a single resource server works
/// across authorization servers.
fn scopes_from_claims(scope: Option<&str>, scp: Option<&[String]>) -> Scopes {
    let mut tokens = scope.unwrap_or_default().to_owned();
    if let Some(scp) = scp {
        for s in scp {
            tokens.push(' ');
            tokens.push_str(s);
        }
    }
    parse_scopes(&tokens)
}

fn parse_scopes(s: &str) -> Scopes {
    let mut scopes = Vec::new();
    let mut dropped: Vec<&str> = Vec::new();
    for tok in s.split_ascii_whitespace() {
        // Standard OIDC scopes the AS grants alongside ours; not a misconfiguration.
        if matches!(
            tok,
            "openid" | "offline_access" | "profile" | "email" | "groups"
        ) {
            continue;
        }
        match tok.parse::<Scope>() {
            Ok(scope) => scopes.push(scope),
            Err(_) => dropped.push(tok),
        }
    }
    if !dropped.is_empty() {
        // WARN, not DEBUG: prod log levels typically filter debug, so an
        // AS issuing tokens with `admin` instead of `kb:admin` would
        // otherwise produce a silent empty `Scopes` and a 403 with no
        // diagnostic. WARN makes the misconfiguration visible.
        tracing::warn!(dropped = ?dropped, "ignoring unrecognized scope tokens");
    }
    Scopes::new(scopes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_scope_string() {
        let s = parse_scopes("kb:read kb:write unknown");
        assert!(s.contains(Scope::KbRead));
        assert!(s.contains(Scope::KbWrite));
        assert!(!s.contains(Scope::KbAdmin));
    }

    #[test]
    fn scopes_from_scp_array() {
        // Authelia/Azure shape: `scp` array, no `scope` string.
        let scp = vec![
            "kb:read".to_owned(),
            "kb:write".to_owned(),
            "kb:admin".to_owned(),
            "offline_access".to_owned(),
        ];
        let s = scopes_from_claims(None, Some(&scp));
        assert!(s.contains(Scope::KbRead));
        assert!(s.contains(Scope::KbWrite));
        assert!(s.contains(Scope::KbAdmin));
    }

    #[test]
    fn scopes_from_scope_string_only() {
        let s = scopes_from_claims(Some("kb:read kb:write"), None);
        assert!(s.contains(Scope::KbRead));
        assert!(s.contains(Scope::KbWrite));
        assert!(!s.contains(Scope::KbAdmin));
    }

    #[test]
    fn scopes_merge_both_shapes() {
        let scp = vec!["kb:admin".to_owned()];
        let s = scopes_from_claims(Some("kb:read"), Some(&scp));
        assert!(s.contains(Scope::KbRead));
        assert!(s.contains(Scope::KbAdmin));
    }

    #[test]
    fn claims_deserialize_scp_array() {
        // The exact shape Authelia 4.39 emits in an `at+jwt` access token.
        let json = r#"{"sub":"u","jti":"j","scp":["kb:read","kb:write"]}"#;
        let claims: Claims = serde_json::from_str(json).unwrap();
        let s = scopes_from_claims(claims.scope.as_deref(), claims.scp.as_deref());
        assert!(s.contains(Scope::KbRead));
        assert!(s.contains(Scope::KbWrite));
    }

    #[test]
    fn fallback_token_id_is_stable_and_prefixed() {
        let a = fallback_token_id("eyJ.aaa.bbb");
        let b = fallback_token_id("eyJ.aaa.bbb");
        let c = fallback_token_id("eyJ.aaa.ccc");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(a.starts_with("oauth:"));
    }
}
