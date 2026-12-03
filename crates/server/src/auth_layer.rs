use std::convert::Infallible;
use std::sync::Arc;

use axum::body::Body;
use axum::body::HttpBody;
use axum::http::{HeaderValue, Request, Response, StatusCode, header};
use axum::response::IntoResponse;
use sklad_auth::{AuthError, JwksCache, TOKEN_PREFIX, TokenStore};
use tower::{Layer, Service};

/// Authentication method that produced a request's identity. Wired into
/// the request extensions alongside the [`sklad_auth::TokenIdentity`] so
/// the 401 path can decide whether to advertise the OAuth Resource-Server
/// metadata URL (RFC 9728) or fall back to the bearer-only realm string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMethod {
    Bearer,
    OAuth,
}

#[derive(Clone)]
pub struct AuthLayer {
    store: Arc<TokenStore>,
    jwks: Option<Arc<JwksCache>>,
    resource_metadata_url: Option<Arc<String>>,
}

impl AuthLayer {
    pub fn new(store: TokenStore) -> Self {
        Self {
            store: Arc::new(store),
            jwks: None,
            resource_metadata_url: None,
        }
    }

    /// Enable the OAuth JWT path alongside bearer-token verification. Tokens
    /// that start with `TOKEN_PREFIX` continue to flow through the bearer
    /// store; all other tokens are dispatched to the JWKS cache.
    pub fn with_oauth(mut self, jwks: JwksCache, resource_metadata_url: String) -> Self {
        self.jwks = Some(Arc::new(jwks));
        self.resource_metadata_url = Some(Arc::new(resource_metadata_url));
        self
    }
}

impl<S> Layer<S> for AuthLayer {
    type Service = AuthService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        AuthService {
            inner,
            store: self.store.clone(),
            jwks: self.jwks.clone(),
            resource_metadata_url: self.resource_metadata_url.clone(),
        }
    }
}

#[derive(Clone)]
pub struct AuthService<S> {
    inner: S,
    store: Arc<TokenStore>,
    jwks: Option<Arc<JwksCache>>,
    resource_metadata_url: Option<Arc<String>>,
}

impl<S, ResBody> Service<Request<Body>> for AuthService<S>
where
    S: Service<Request<Body>, Response = Response<ResBody>, Error = Infallible>
        + Clone
        + Send
        + 'static,
    S::Future: Send + 'static,
    ResBody: HttpBody<Data = axum::body::Bytes> + Send + 'static,
    ResBody::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    type Response = Response<Body>;
    type Error = Infallible;
    type Future = std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>,
    >;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: Request<Body>) -> Self::Future {
        let store = self.store.clone();
        let jwks = self.jwks.clone();
        let resource_metadata_url = self.resource_metadata_url.clone();
        // Standard Tower "ready service" dance: poll_ready was called on
        // `self.inner`, but we must call the future on that same ready
        // clone — swap it out and replace with a fresh clone for the next
        // request.
        let mut inner = self.inner.clone();
        std::mem::swap(&mut self.inner, &mut inner);

        Box::pin(async move {
            // Borrow once and reuse on every 401 branch — keeps the
            // dispatcher readable and avoids re-`as_deref().map(...)` noise.
            let metadata_url: Option<&str> = resource_metadata_url.as_deref().map(|s| s.as_str());
            // Pre-token 401s (missing header / malformed bearer) cannot
            // know which auth method the caller intended. When OAuth is
            // configured, advertise the OAuth metadata URL so RFC 9728
            // discovery still works on the initial unauthenticated request.
            let pre_token_method = if jwks.is_some() {
                AuthMethod::OAuth
            } else {
                AuthMethod::Bearer
            };

            let auth_header = req
                .headers()
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok());

            let token = match auth_header {
                None => {
                    return Ok(auth_error_response(
                        AuthError::Missing,
                        pre_token_method,
                        metadata_url,
                    ));
                }
                Some(val) => {
                    let trimmed = val.trim();
                    let mut parts = trimmed.split_ascii_whitespace();
                    let Some(_) = parts.next().filter(|s| s.eq_ignore_ascii_case("bearer")) else {
                        return Ok(auth_error_response(
                            AuthError::Malformed,
                            pre_token_method,
                            metadata_url,
                        ));
                    };
                    let Some(token) = parts.next() else {
                        return Ok(auth_error_response(
                            AuthError::Malformed,
                            pre_token_method,
                            metadata_url,
                        ));
                    };
                    if parts.next().is_some() {
                        return Ok(auth_error_response(
                            AuthError::Malformed,
                            pre_token_method,
                            metadata_url,
                        ));
                    }
                    token
                }
            };

            // Dispatch: bearer tokens start with `TOKEN_PREFIX` (kbsk_);
            // everything else is routed to the JWT path when OAuth is
            // configured. Non-JWT shapes that reach the JWKS verifier are
            // rejected by `decode_header` as `AuthError::Malformed`.
            let (verify_result, method): (Result<_, AuthError>, AuthMethod) =
                match (token.starts_with(TOKEN_PREFIX), jwks.as_ref()) {
                    (true, _) => {
                        tracing::debug!("dispatching token to bearer store");
                        (store.verify(token).await, AuthMethod::Bearer)
                    }
                    (false, Some(jwks)) => {
                        tracing::debug!("dispatching token to OAuth JWKS verifier");
                        (jwks.verify(token).await, AuthMethod::OAuth)
                    }
                    // OAuth not configured and token lacks the bearer
                    // prefix. `Malformed` is a more accurate signal than
                    // `Unknown` for metrics — `unknown_token` should mean
                    // "looked it up and missed", not "wrong shape".
                    (false, None) => {
                        tracing::debug!(
                            "rejecting non-bearer-prefixed token: OAuth path not configured"
                        );
                        (Err(AuthError::Malformed), AuthMethod::Bearer)
                    }
                };

            match verify_result {
                Ok(identity) => {
                    tracing::info!(
                        token_id = %identity.token_id,
                        token_name = %identity.token_name,
                        scopes_granted = %identity.scopes,
                        auth_method = ?method,
                        "authenticated request",
                    );
                    req.extensions_mut().insert(identity);
                    req.extensions_mut().insert(method);
                    let resp = inner.call(req).await?;
                    Ok(resp.map(Body::new))
                }
                // When OAuth is configured, always advertise the OAuth
                // metadata URL on 401 — even when the failed token took
                // the bearer-store path. An MCP client that sent a stray
                // `kbsk_…` would otherwise see a bare-realm 401 with no
                // hint about the AS. The OAuth method is correct because
                // discovery (RFC 9728) is the only useful next step.
                Err(e) => {
                    let advertise = if jwks.is_some() {
                        AuthMethod::OAuth
                    } else {
                        method
                    };
                    Ok(auth_error_response(e, advertise, metadata_url))
                }
            }
        })
    }
}

fn auth_error_response(
    err: AuthError,
    method: AuthMethod,
    resource_metadata_url: Option<&str>,
) -> Response<Body> {
    let status = match err.status_code() {
        401 => StatusCode::UNAUTHORIZED,
        403 => StatusCode::FORBIDDEN,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };

    let error_message = if matches!(err, AuthError::Internal(_)) {
        tracing::error!("internal auth error: {err}");
        "internal error".to_string()
    } else {
        err.to_string()
    };

    let body = serde_json::json!({
        "error": error_message,
        "code": err.error_code(),
    });

    let mut response = (status, body.to_string()).into_response();

    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );

    if status == StatusCode::UNAUTHORIZED {
        // `resource_metadata_url` is operator-supplied via config. Any
        // value that fails `HeaderValue::from_str` (CR/LF, `"`, control
        // bytes) would otherwise panic via `.parse().unwrap()`. Fall back
        // to the bare realm string instead of taking the process down.
        let value = www_authenticate_value(method, resource_metadata_url);
        let header_value = HeaderValue::from_str(&value).unwrap_or_else(|_| {
            // Truncate so a misconfigured URL with embedded secrets/control
            // bytes does not splatter the log line. Logged at ERROR because
            // the fallback drops the OAuth metadata URL, breaking RFC 9728
            // discovery — clients see 401s with no way to find the AS.
            let preview: String = value.chars().take(64).collect();
            tracing::error!(
                value_preview = %preview,
                "WWW-Authenticate value not header-safe; falling back to bare realm \
                 (OAuth discovery broken until oauth.resource_metadata_url is fixed)"
            );
            metrics::counter!("kbmcp_www_authenticate_fallback_total").increment(1);
            HeaderValue::from_static(r#"Bearer realm="kb-mcp""#)
        });
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, header_value);
    }

    response
}

/// Build the `WWW-Authenticate` value. When the request hit the OAuth path
/// and a resource-metadata URL is configured, append the `resource_metadata`
/// parameter so MCP clients can discover the AS via RFC 9728. Bearer-only
/// failures keep the original kb-mcp realm string for backward compat.
pub fn www_authenticate_value(method: AuthMethod, resource_metadata_url: Option<&str>) -> String {
    match (method, resource_metadata_url) {
        (AuthMethod::OAuth, Some(url)) => {
            format!(r#"Bearer realm="kb-mcp", resource_metadata="{url}""#)
        }
        _ => r#"Bearer realm="kb-mcp""#.to_owned(),
    }
}
