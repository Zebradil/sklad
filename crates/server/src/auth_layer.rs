use std::convert::Infallible;
use std::sync::Arc;

use axum::body::Body;
use axum::body::HttpBody;
use axum::http::{Request, Response, StatusCode, header};
use axum::response::IntoResponse;
use kbmcp_auth::{AuthError, TokenStore};
use tower::{Layer, Service};

#[derive(Clone)]
pub struct AuthLayer {
    store: Arc<TokenStore>,
}

impl AuthLayer {
    pub fn new(store: TokenStore) -> Self {
        Self {
            store: Arc::new(store),
        }
    }
}

impl<S> Layer<S> for AuthLayer {
    type Service = AuthService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        AuthService {
            inner,
            store: self.store.clone(),
        }
    }
}

#[derive(Clone)]
pub struct AuthService<S> {
    inner: S,
    store: Arc<TokenStore>,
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
        let mut inner = self.inner.clone();
        std::mem::swap(&mut self.inner, &mut inner);

        Box::pin(async move {
            let auth_header = req
                .headers()
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok());

            let token = match auth_header {
                None => {
                    return Ok(auth_error_response(AuthError::Missing));
                }
                Some(val) => {
                    let trimmed = val.trim();
                    let mut parts = trimmed.split_ascii_whitespace();
                    let Some(_) = parts.next().filter(|s| s.eq_ignore_ascii_case("bearer")) else {
                        return Ok(auth_error_response(AuthError::Malformed));
                    };
                    let Some(token) = parts.next() else {
                        return Ok(auth_error_response(AuthError::Malformed));
                    };
                    if parts.next().is_some() {
                        return Ok(auth_error_response(AuthError::Malformed));
                    }
                    token
                }
            };

            match store.verify(token).await {
                Ok(identity) => {
                    tracing::info!(
                        token_id = %identity.token_id,
                        token_name = %identity.token_name,
                        scopes_granted = %identity.scopes,
                        "authenticated request",
                    );
                    req.extensions_mut().insert(identity);
                    let resp = inner.call(req).await?;
                    Ok(resp.map(Body::new))
                }
                Err(e) => Ok(auth_error_response(e)),
            }
        })
    }
}

fn auth_error_response(err: AuthError) -> Response<Body> {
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

    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());

    if status == StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            www_authenticate_value().parse().unwrap(),
        );
    }

    response
}

fn www_authenticate_value() -> &'static str {
    r#"Bearer realm="kb-mcp""#
}
