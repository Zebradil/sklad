//! Single place the HTTP router is assembled.
//!
//! The binary and every integration test compose the same router through
//! [`build`], so a test exercises the real route table — including which
//! prefixes shadow the web fallback — rather than a hand-rolled lookalike.

use std::convert::Infallible;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::response::IntoResponse;
use axum::routing::get;
use tower::Service;

use crate::health::{ReadyState, healthz, readyz};
use crate::web::WebState;
use crate::well_known::{MetadataBody, metadata as oauth_metadata};

/// RFC 9728 metadata document plus the paths it is served at. More than one
/// path because clients look for the resource-suffixed form
/// (`…/oauth-protected-resource/mcp`) while already-configured ones cached
/// the host-root form.
pub struct OauthMetadataRoutes {
    pub paths: Vec<String>,
    pub body: MetadataBody,
}

/// Everything the router needs beyond the MCP service itself.
#[derive(Default)]
pub struct RouterParts {
    pub ready: Option<ReadyState>,
    pub oauth_metadata: Option<OauthMetadataRoutes>,
    /// `Some` only when `web.enabled` — the HTML surface is off by default.
    pub web: Option<WebState>,
}

pub fn build<S>(mcp: S, parts: RouterParts) -> Router
where
    S: Service<Request<Body>, Error = Infallible> + Clone + Send + Sync + 'static,
    S::Response: IntoResponse,
    S::Future: Send + 'static,
{
    let mut router = Router::new()
        .route("/healthz", get(healthz))
        .nest_service("/mcp", mcp);

    if let Some(ready) = parts.ready {
        router = router.route("/readyz", get(readyz).with_state(ready));
    }

    if let Some(oauth) = parts.oauth_metadata {
        for path in &oauth.paths {
            router = router.route(path, get(oauth_metadata).with_state(oauth.body.clone()));
        }
    }

    // Merged last: the web routes carry a fallback, and every route above
    // takes precedence over it.
    if let Some(web) = parts.web {
        router = router.merge(crate::web::routes(web));
    }

    router
}
