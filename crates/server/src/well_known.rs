//! RFC 9728 — OAuth 2.0 Protected Resource Metadata.
//!
//! `GET /.well-known/oauth-protected-resource` returns the JSON document MCP
//! clients (e.g. Claude.ai Custom Connectors) read to discover this server's
//! authorization server and supported scopes. No authentication required.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Serialize)]
pub struct ProtectedResourceMetadata {
    /// Canonical URL of the protected resource (e.g. `https://kb.<domain>/mcp`).
    pub resource: String,
    /// One or more authorization-server issuer URLs (RFC 8414).
    pub authorization_servers: Vec<String>,
    /// How clients should present access tokens. We only accept the
    /// `Authorization: Bearer …` header.
    pub bearer_methods_supported: Vec<String>,
    /// Scope strings the resource recognizes.
    pub scopes_supported: Vec<String>,
    /// Human-facing documentation URL.
    pub resource_documentation: String,
}

/// Precomputed JSON body served at `/.well-known/oauth-protected-resource`.
/// The metadata document is immutable once the server has started, so
/// rendering it once at boot and serving the cached bytes avoids a
/// per-request clone + serde round-trip on every discovery hit.
///
/// Stored as [`Bytes`] (refcounted) so the per-request `.clone()` on the
/// extractor state and the body payload are O(1) — a `Vec<u8>` would be
/// memcpy'd on every hit, defeating the precompute.
#[derive(Clone)]
pub struct MetadataBody {
    body: Bytes,
    /// Strong ETag derived from the body bytes — lets clients (and Caddy)
    /// revalidate cheaply after a redeploy that changes the document,
    /// instead of waiting out the full max-age window.
    etag: HeaderValue,
}

impl MetadataBody {
    pub fn new(meta: &ProtectedResourceMetadata) -> Self {
        // serde_json::to_vec on the small static document does not fail in
        // practice (no non-string keys, no NaN). Falling back to an empty
        // object would mask a programmer error; panic instead.
        let body = serde_json::to_vec(meta).expect("metadata document serializes");
        let digest = Sha256::digest(&body);
        let mut hex = String::with_capacity(2 + 32);
        hex.push('"');
        for b in digest.iter().take(16) {
            use std::fmt::Write;
            let _ = write!(hex, "{b:02x}");
        }
        hex.push('"');
        let etag = HeaderValue::from_str(&hex).expect("hex+quotes header-safe");
        Self {
            body: Bytes::from(body),
            etag,
        }
    }
}

pub async fn metadata(State(body): State<MetadataBody>, headers: HeaderMap) -> Response {
    // If-None-Match: short-circuit with 304 so revalidation skips the body.
    // Per RFC 9110 §13.1.2 the header may be `*` or a comma-separated list
    // of entity-tags (`W/"…", "…"`); an exact-eq check would miss a
    // compliant client that sends multiple ETags or our strong tag prefixed
    // with `W/`. Strong-compare each entry against the precomputed strong
    // tag — our document is immutable so we accept the weak form too.
    if let Some(inm) = headers.get(header::IF_NONE_MATCH) {
        if if_none_match_matches(inm, &body.etag) {
            let mut resp = StatusCode::NOT_MODIFIED.into_response();
            let h = resp.headers_mut();
            h.insert(header::ETAG, body.etag.clone());
            // Echo Cache-Control on 304 so intermediaries that gate
            // freshness on its presence don't immediately re-validate.
            h.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=3600"),
            );
            return resp;
        }
    }
    // The document is immutable for the lifetime of this process. Allow
    // shared caches (Caddy, CDN, Claude.ai) to hold it for an hour so
    // discovery doesn't re-hit the origin on every Custom Connector boot.
    // The ETag lets caches revalidate cheaply after a redeploy.
    (
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            ),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=3600"),
            ),
            (header::ETAG, body.etag.clone()),
        ],
        body.body,
    )
        .into_response()
}

/// `*` or list-membership check against `etag`. Strips an optional `W/`
/// weakness prefix on each entry so a cache that records our tag as weak
/// still revalidates. The stored `etag` is always strong.
fn if_none_match_matches(inm: &HeaderValue, etag: &HeaderValue) -> bool {
    let Ok(raw) = inm.to_str() else {
        return false;
    };
    let raw = raw.trim();
    if raw == "*" {
        return true;
    }
    let Ok(etag_str) = etag.to_str() else {
        return false;
    };
    for entry in raw.split(',') {
        let entry = entry.trim();
        let stripped = entry.strip_prefix("W/").unwrap_or(entry);
        if stripped == etag_str {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hv(s: &str) -> HeaderValue {
        HeaderValue::from_str(s).unwrap()
    }

    #[test]
    fn exact_match() {
        let etag = hv("\"abc123\"");
        assert!(if_none_match_matches(&hv("\"abc123\""), &etag));
    }

    #[test]
    fn weak_match() {
        let etag = hv("\"abc123\"");
        assert!(if_none_match_matches(&hv("W/\"abc123\""), &etag));
    }

    #[test]
    fn list_match() {
        let etag = hv("\"abc123\"");
        assert!(if_none_match_matches(
            &hv("\"other\", W/\"abc123\", \"third\""),
            &etag,
        ));
    }

    #[test]
    fn star_match() {
        let etag = hv("\"abc123\"");
        assert!(if_none_match_matches(&hv("*"), &etag));
    }

    #[test]
    fn no_match() {
        let etag = hv("\"abc123\"");
        assert!(!if_none_match_matches(&hv("\"different\""), &etag));
    }
}
