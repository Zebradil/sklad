//! Layer 3 integration test (test-plan.md): exercise the real
//! `AuthLayer::with_oauth` / `JwksCache` JWT path end-to-end.
//!
//! A `wiremock` server stands in for the authorization server's JWKS
//! endpoint; tokens are signed with the matching RSA private key via
//! `jsonwebtoken`. Asserts (a) a valid token completes the MCP handshake and
//! a `kb_ping` tool call, (b) the `WWW-Authenticate` header advertises the
//! RFC 9728 resource-metadata URL on missing / expired / wrong-audience
//! tokens, and (c) `/.well-known/oauth-protected-resource` serves the
//! expected document.

use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use kbmcp_auth::{JwksCache, OauthConfig, TokenStore};
use kbmcp_server::auth_layer::AuthLayer;
use kbmcp_server::well_known::{MetadataBody, ProtectedResourceMetadata};
use reqwest::Client;
use serde_json::{Value, json};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tower::Layer;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

// Deterministic 2048-bit RSA test key (generated for this test only — not a
// secret). The matching public modulus/exponent are served as a JWK below.
const RSA_PKCS1_PEM: &[u8] = b"-----BEGIN RSA PRIVATE KEY-----
MIIEpAIBAAKCAQEA3BfUXpJ6AEV8bLPxq1htZBo8FAe+worzWvNRvzq7apnnU/Bq
oVeK2uPuv+sgBDR1ClRwCpe5b3E9G2K6hdxXzKNEBg3wSixE6AlqQ/wMQcvbyHC6
ruZX+QEMk3yx7D0h9Kea00S/gDKQDh9CUm0bWxJAsvgJS4wt806FAmX6UQ1sHrEP
mEKJSWyYhxc4vL/Vj0AjDAam0XufNNvXnY8Hj77zbDm0igzVw5VYV8I3cNoP+cT7
SWWuCbOEvCOoLy12n/mnIIg5uW1G3M4G0BmSNL7ODllUnFJMgfLMrBmX646jdjgn
r9IO9yk4auyCzOJKFggo9Ks61+Rw9+6LrDs+cQIDAQABAoIBAGgUnMlcW3VlZsHB
FrgAyTpdbavLPdqh+xM3naDhFWAEB/EZ8FL8Ix4ATBdWCX3zkKWh6JoZxgd9dXhN
6AcFfD+5taFnVgq9hJh2W1prByDWVskjBiVPqKqIZHoarckZ38TivcTK7gSh5J3J
CoQQNK+MoiwAP+UKFXDJ4PyRXR6WadeDwpXMJ6BZ6kDOvwOgCRlGwgxV242+3U1L
yBeQ9gPjhEOHFSVYoC6OvOxc57U0al7ki4F0zPMzItjXvRx03Um26Shpt/x/HK8W
+fi5tklKfTsOx5+aM2LCoaVf6H7ZBbN5DQfUl5Me1d4TWoVBCTtm9QbtNMahaxse
99ilY0ECgYEA75Txpi2o4SFiOxpzfNsNvT+/HJhk7b3BkMeSAlPAv64m/JOECHCv
4fBUBF99ald3+ydQY2J3fkaUp/ElcsOXY+zGWKA+izJQbIA5Kn0xR/A/eBe4vg+6
pfrdcL1pQUppPGNcb8Al0vbV7bsXEpeE9PItYOFcFCC/1JEJvVnb50MCgYEA6yz9
LkKyhln8RJ8NM5oSNGJnjmwIexASg6/0rPNtsIOt1gMKUTNJFRIse8qXXpflMNA3
tmHW8GPUiW5kMH7dn/5/rFewoi9uDraN6c6U50CohE6MeiXBIAK9CakofgY9BbLJ
NiUNpL4w2ucAc9aCFiCuXwXxN/9Av1JTRRLTJjsCgYEAxZxs1UzEBy2qAGYI6+si
of56e/OXDCGADxMNc63xRik3Lw3d0bhg2lOIeTLqF1SeOiJrRA5r0VQWOY/F+6so
q9sYnvFNpTKS82uvu0QX6eZX845dayc+JLmO/Pa+YoQl2RF7pREwIZpHShcPKN6h
ZAh9NXOsp0177LDU/8GmiFECgYBIzzrrUZb35XAmxp9NtIuiUD0DaQsPHqC8yIMV
8J+rIHl3YqWVEi20KlY/VS+cB6bbf/tfqdbjweSRT+4Q3ZY77I0WjGeRLuICCB7T
njOXjPsfSzpOrtWl1XM1RHvW2JOX6gxFiR86O+/gNdh8BJNtylxx6uMNlSc0lIZX
QkbA9QKBgQDK6jmMz3WIMQdxO4v89Ok9RT32olVxT/xv5SsJOGVUZObWvvh6V9sl
M7rYMa6Z9aFxqDQpcLEru2uxHGGtZQQ55gpszN7JTcaog3aF5Kc4CzPWUtbiEUw0
fNpmfqz+6JkwzWoBpAbWu52pQvF5tfqytKNW2fA8Ctr2mcEJmaoM0w==
-----END RSA PRIVATE KEY-----";

const JWK_N: &str = "3BfUXpJ6AEV8bLPxq1htZBo8FAe-worzWvNRvzq7apnnU_BqoVeK2uPuv-sgBDR1ClRwCpe5b3E9G2K6hdxXzKNEBg3wSixE6AlqQ_wMQcvbyHC6ruZX-QEMk3yx7D0h9Kea00S_gDKQDh9CUm0bWxJAsvgJS4wt806FAmX6UQ1sHrEPmEKJSWyYhxc4vL_Vj0AjDAam0XufNNvXnY8Hj77zbDm0igzVw5VYV8I3cNoP-cT7SWWuCbOEvCOoLy12n_mnIIg5uW1G3M4G0BmSNL7ODllUnFJMgfLMrBmX646jdjgnr9IO9yk4auyCzOJKFggo9Ks61-Rw9-6LrDs-cQ";
const JWK_E: &str = "AQAB";
const KID: &str = "test-key-1";

const ISSUER: &str = "https://issuer.test/";
const AUDIENCE: &str = "https://kb.test/mcp";
const RESOURCE_METADATA_URL: &str = "https://kb.test/.well-known/oauth-protected-resource";

fn jwks_document() -> Value {
    json!({
        "keys": [{
            "kty": "RSA",
            "use": "sig",
            "alg": "RS256",
            "kid": KID,
            "n": JWK_N,
            "e": JWK_E,
        }]
    })
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// Sign a token with the test key. `exp_offset` is added to the current time
/// (negative => already expired); `aud` lets a test forge a wrong audience.
fn sign_token(aud: &str, exp_offset: i64, scope: &str) -> String {
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(KID.to_owned());
    let iat = now();
    let exp = (iat as i64 + exp_offset) as u64;
    let claims = json!({
        "iss": ISSUER,
        "aud": aud,
        "sub": "user-123",
        "jti": "token-abc",
        "iat": iat,
        "exp": exp,
        "scope": scope,
    });
    let key = EncodingKey::from_rsa_pem(RSA_PKCS1_PEM).expect("valid test RSA PEM");
    encode(&header, &claims, &key).expect("sign token")
}

struct OauthTestServer {
    url: String,
    base: String,
    // Kept alive for the duration of the test so the JWKS endpoint stays up.
    _mock: MockServer,
    _dir: tempfile::TempDir,
}

async fn spawn_oauth_server() -> OauthTestServer {
    // 1. Fake authorization-server JWKS endpoint.
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/jwks.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(jwks_document()))
        .mount(&mock)
        .await;
    let jwks_uri = format!("{}/jwks.json", mock.uri());

    // 2. Bearer store (empty — every token in this test takes the JWT path).
    let dir = tempfile::tempdir().unwrap();
    let store = TokenStore::open(&dir.path().join("auth.sqlite"))
        .await
        .unwrap();
    store.migrate().await.unwrap();

    // 3. OAuth config + JWKS cache wired into the auth layer.
    let oauth_cfg = OauthConfig {
        issuer: ISSUER.to_owned(),
        audience: AUDIENCE.to_owned(),
        jwks_uri,
        jwks_refresh: Duration::from_secs(900),
    };
    let cache = JwksCache::new(oauth_cfg).unwrap();
    let auth = AuthLayer::new(store).with_oauth(cache, RESOURCE_METADATA_URL.to_owned());

    // 4. MCP service (same construction as the other server tests).
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ct = tokio_util::sync::CancellationToken::new();
    let server_version = kbmcp_tools::version().to_owned();
    let root = std::sync::Arc::new(kbmcp_storage::fs::Root::new(dir.path().to_path_buf()).unwrap());
    let index = {
        std::fs::create_dir_all(dir.path().join(".kb")).unwrap();
        std::fs::write(dir.path().join(".kb/framework.toml"), "version = 1\n").unwrap();
        std::sync::Arc::new(kbmcp_storage::kb::Kb::load(dir.path()).unwrap())
    };
    let mcp_service = rmcp::transport::streamable_http_server::StreamableHttpService::new(
        move || {
            Ok(kbmcp_tools::KbMcpHandler::new(
                server_version.clone(),
                std::sync::Arc::clone(&root),
                std::sync::Arc::clone(&index),
                "UTC".to_owned(),
            ))
        },
        rmcp::transport::streamable_http_server::session::local::LocalSessionManager::default()
            .into(),
        rmcp::transport::streamable_http_server::StreamableHttpServerConfig::default()
            .with_cancellation_token(ct.child_token()),
    );

    // 5. RFC 9728 metadata document at the well-known path.
    let doc = ProtectedResourceMetadata {
        resource: AUDIENCE.to_owned(),
        authorization_servers: vec![ISSUER.to_owned()],
        bearer_methods_supported: vec!["header".to_owned()],
        scopes_supported: vec!["kb:read".to_owned(), "kb:write".to_owned()],
        resource_documentation: "https://kb.test/docs".to_owned(),
    };
    let body = MetadataBody::new(&doc);

    let router = kbmcp_server::router::build(
        auth.layer(mcp_service),
        kbmcp_server::router::RouterParts {
            oauth_metadata: Some(kbmcp_server::router::OauthMetadataRoutes {
                paths: vec!["/.well-known/oauth-protected-resource".to_owned()],
                body,
            }),
            ..Default::default()
        },
    );

    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    OauthTestServer {
        url: format!("http://{addr}/mcp"),
        base: format!("http://{addr}"),
        _mock: mock,
        _dir: dir,
    }
}

fn jsonrpc(method: &str, params: Option<Value>, id: Option<Value>) -> Value {
    let mut req = json!({ "jsonrpc": "2.0", "method": method });
    if let Some(p) = params {
        req["params"] = p;
    }
    if let Some(i) = id {
        req["id"] = i;
    }
    req
}

async fn post_rpc(
    client: &Client,
    url: &str,
    body: &Value,
    session_id: Option<&str>,
    bearer: Option<&str>,
) -> (
    reqwest::StatusCode,
    Value,
    Option<String>,
    reqwest::header::HeaderMap,
) {
    let mut req = client
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream");
    if let Some(sid) = session_id {
        req = req.header("Mcp-Session-Id", sid);
    }
    if let Some(token) = bearer {
        req = req.header("Authorization", format!("Bearer {token}"));
    }
    let resp = req.json(body).send().await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let sid = headers
        .get("Mcp-Session-Id")
        .map(|v| v.to_str().unwrap().to_owned());
    let text = resp.text().await.unwrap();
    let json = parse_response(&text);
    (status, json, sid, headers)
}

fn parse_response(text: &str) -> Value {
    if let Ok(v) = serde_json::from_str::<Value>(text) {
        return v;
    }
    for line in text.lines() {
        if let Some(data) = line.strip_prefix("data:") {
            let data = data.trim();
            if !data.is_empty()
                && let Ok(v) = serde_json::from_str::<Value>(data)
            {
                return v;
            }
        }
    }
    panic!("could not parse response as JSON or SSE:\n{text}");
}

fn init_request() -> Value {
    jsonrpc(
        "initialize",
        Some(json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "0.0.1" }
        })),
        Some(json!(1)),
    )
}

// --- (a) valid JWT completes the handshake + tool call ---

#[tokio::test]
async fn valid_jwt_completes_handshake_and_ping() {
    let server = spawn_oauth_server().await;
    let client = Client::new();
    let token = sign_token(AUDIENCE, 3600, "kb:read kb:write");

    // 1. initialize
    let (status, resp, session_id, _) =
        post_rpc(&client, &server.url, &init_request(), None, Some(&token)).await;
    assert_eq!(status, 200, "initialize: {resp}");
    let session_id = session_id.expect("session id");
    assert_eq!(resp["result"]["serverInfo"]["name"], "kb-mcp");

    // 2. initialized notification
    let notif = jsonrpc("notifications/initialized", None, None);
    client
        .post(&server.url)
        .header("Content-Type", "application/json")
        .header("Mcp-Session-Id", &session_id)
        .header("Authorization", format!("Bearer {token}"))
        .json(&notif)
        .send()
        .await
        .unwrap();

    // 3. kb_ping
    let call = jsonrpc(
        "tools/call",
        Some(json!({ "name": "kb_ping" })),
        Some(json!(2)),
    );
    let (status, resp, _, _) =
        post_rpc(&client, &server.url, &call, Some(&session_id), Some(&token)).await;
    assert_eq!(status, 200);
    let content = &resp["result"]["content"][0];
    let ping: Value = serde_json::from_str(content["text"].as_str().unwrap()).unwrap();
    assert_eq!(ping["ok"], true);
}

// --- (b) WWW-Authenticate on the failure paths ---

fn assert_advertises_metadata(headers: &reqwest::header::HeaderMap) {
    let www = headers
        .get("www-authenticate")
        .expect("WWW-Authenticate present")
        .to_str()
        .unwrap();
    assert!(www.contains(r#"realm="kb-mcp""#), "realm missing: {www}");
    assert!(
        www.contains(&format!(r#"resource_metadata="{RESOURCE_METADATA_URL}""#)),
        "resource_metadata missing: {www}"
    );
}

#[tokio::test]
async fn missing_token_advertises_oauth_metadata() {
    let server = spawn_oauth_server().await;
    let client = Client::new();
    let (status, body, _, headers) =
        post_rpc(&client, &server.url, &init_request(), None, None).await;
    assert_eq!(status, 401);
    assert_eq!(body["code"], "missing_token");
    assert_advertises_metadata(&headers);
}

#[tokio::test]
async fn expired_jwt_returns_401_with_metadata() {
    let server = spawn_oauth_server().await;
    let client = Client::new();
    let token = sign_token(AUDIENCE, -3600, "kb:read");
    let (status, body, _, headers) =
        post_rpc(&client, &server.url, &init_request(), None, Some(&token)).await;
    assert_eq!(status, 401);
    assert_eq!(body["code"], "expired_token");
    assert_advertises_metadata(&headers);
}

#[tokio::test]
async fn wrong_audience_jwt_returns_401_with_metadata() {
    let server = spawn_oauth_server().await;
    let client = Client::new();
    let token = sign_token("https://wrong.test/mcp", 3600, "kb:read");
    let (status, body, _, headers) =
        post_rpc(&client, &server.url, &init_request(), None, Some(&token)).await;
    assert_eq!(status, 401);
    assert_eq!(body["code"], "invalid_audience");
    assert_advertises_metadata(&headers);
}

// --- (c) RFC 9728 protected-resource metadata document ---

#[tokio::test]
async fn well_known_serves_protected_resource_metadata() {
    let server = spawn_oauth_server().await;
    let client = Client::new();
    let resp = client
        .get(format!(
            "{}/.well-known/oauth-protected-resource",
            server.base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers().get("content-type").unwrap(),
        "application/json"
    );
    let doc: Value = resp.json().await.unwrap();
    assert_eq!(doc["resource"], AUDIENCE);
    assert_eq!(doc["authorization_servers"][0], ISSUER);
    assert_eq!(doc["bearer_methods_supported"][0], "header");
    let scopes = doc["scopes_supported"].as_array().unwrap();
    assert!(scopes.iter().any(|s| s == "kb:read"));
    assert!(scopes.iter().any(|s| s == "kb:write"));
}
