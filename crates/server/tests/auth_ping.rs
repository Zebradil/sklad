use reqwest::Client;
use serde_json::{Value, json};
use sklad_auth::{Scope, Scopes, TokenStore};
use sklad_server::auth_layer::AuthLayer;
use tower::Layer;

struct TestServer {
    url: String,
    token: String,
    token_id: String,
    store: TokenStore,
    _dir: tempfile::TempDir,
}

async fn spawn_authed_server() -> TestServer {
    spawn_server_with_scopes(vec![Scope::KbRead]).await
}

async fn spawn_server_with_scopes(scopes: Vec<Scope>) -> TestServer {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("auth.sqlite");

    let store = TokenStore::open(&db_path).await.unwrap();
    store.migrate().await.unwrap();

    let issued = store
        .issue("test-token", Scopes::new(scopes))
        .await
        .unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let ct = tokio_util::sync::CancellationToken::new();
    let server_version = sklad_tools::version().to_owned();
    let root = std::sync::Arc::new(sklad_storage::fs::Root::new(dir.path().to_path_buf()).unwrap());
    let index = {
        std::fs::create_dir_all(dir.path().join(".kb")).unwrap();
        std::fs::write(dir.path().join(".kb/framework.toml"), "version = 1\n").unwrap();
        std::sync::Arc::new(sklad_storage::kb::Kb::load(dir.path()).unwrap())
    };
    let mcp_service = rmcp::transport::streamable_http_server::StreamableHttpService::new(
        move || {
            Ok(sklad_tools::KbMcpHandler::new(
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

    let auth = AuthLayer::new(store.clone());

    let router = sklad_server::router::build(
        auth.layer(mcp_service),
        sklad_server::router::RouterParts::default(),
    );

    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    TestServer {
        url: format!("http://{addr}/mcp"),
        token: issued.plaintext,
        token_id: issued.id,
        store,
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
) -> (reqwest::StatusCode, Value, Option<String>) {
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
    let sid = resp
        .headers()
        .get("Mcp-Session-Id")
        .map(|v| v.to_str().unwrap().to_owned());
    let text = resp.text().await.unwrap();
    let json = parse_response(&text);
    (status, json, sid)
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

// --- Test cases ---

#[tokio::test]
async fn no_auth_header_returns_401() {
    let server = spawn_authed_server().await;
    let client = Client::new();

    let init_req = jsonrpc(
        "initialize",
        Some(json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "0.0.1" }
        })),
        Some(json!(1)),
    );

    let (status, body, _) = post_rpc(&client, &server.url, &init_req, None, None).await;

    assert_eq!(status, 401);
    assert_eq!(body["code"], "missing_token");
    assert!(body["error"].as_str().unwrap().contains("missing"));
}

#[tokio::test]
async fn malformed_auth_header_returns_401() {
    let server = spawn_authed_server().await;
    let client = Client::new();

    let init_req = jsonrpc(
        "initialize",
        Some(
            json!({"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "t", "version": "0.0.1"}}),
        ),
        Some(json!(1)),
    );

    let resp = client
        .post(&server.url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Authorization", "Basic dXNlcjpwYXNz")
        .json(&init_req)
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 401);
    let body: Value = serde_json::from_str(&resp.text().await.unwrap()).unwrap();
    assert_eq!(body["code"], "malformed_token");
}

#[tokio::test]
async fn unknown_token_returns_401() {
    let server = spawn_authed_server().await;
    let client = Client::new();

    let init_req = jsonrpc(
        "initialize",
        Some(
            json!({"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "t", "version": "0.0.1"}}),
        ),
        Some(json!(1)),
    );

    let (status, body, _) = post_rpc(
        &client,
        &server.url,
        &init_req,
        None,
        Some("kbsk_zzzzzzzz_YWJjZGVmZ2hpamtsbW5vcHFyc3R1dnd4eXoxMjM0abc"),
    )
    .await;

    assert_eq!(status, 401);
    assert_eq!(body["code"], "unknown_token");
}

#[tokio::test]
async fn revoked_token_returns_401() {
    let server = spawn_authed_server().await;
    let client = Client::new();

    server.store.revoke(&server.token_id).await.unwrap();

    let init_req = jsonrpc(
        "initialize",
        Some(
            json!({"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "t", "version": "0.0.1"}}),
        ),
        Some(json!(1)),
    );

    let (status, body, _) =
        post_rpc(&client, &server.url, &init_req, None, Some(&server.token)).await;

    assert_eq!(status, 401);
    assert_eq!(body["code"], "revoked_token");
}

#[tokio::test]
async fn valid_token_returns_200_and_completes_handshake() {
    let server = spawn_authed_server().await;
    let client = Client::new();

    // 1. initialize
    let init_req = jsonrpc(
        "initialize",
        Some(json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "0.0.1" }
        })),
        Some(json!(1)),
    );
    let (status, resp, session_id) =
        post_rpc(&client, &server.url, &init_req, None, Some(&server.token)).await;

    assert_eq!(status, 200);
    let session_id = session_id.expect("session id");
    assert_eq!(resp["result"]["serverInfo"]["name"], "kb-mcp");

    // 2. initialized notification
    let notif = jsonrpc("notifications/initialized", None, None);
    client
        .post(&server.url)
        .header("Content-Type", "application/json")
        .header("Mcp-Session-Id", &session_id)
        .header("Authorization", format!("Bearer {}", server.token))
        .json(&notif)
        .send()
        .await
        .unwrap();

    // 3. call kb_ping
    let call_req = jsonrpc(
        "tools/call",
        Some(json!({ "name": "kb_ping" })),
        Some(json!(2)),
    );
    let (status, resp, _) = post_rpc(
        &client,
        &server.url,
        &call_req,
        Some(&session_id),
        Some(&server.token),
    )
    .await;

    assert_eq!(status, 200);
    let content = &resp["result"]["content"][0];
    assert_eq!(content["type"], "text");
    let ping_body: Value = serde_json::from_str(content["text"].as_str().unwrap()).unwrap();
    assert_eq!(ping_body["ok"], true);
}

#[tokio::test]
async fn healthz_does_not_require_auth() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("auth.sqlite");
    let store = TokenStore::open(&db_path).await.unwrap();
    store.migrate().await.unwrap();

    let ct = tokio_util::sync::CancellationToken::new();
    let server_version = sklad_tools::version().to_owned();
    let root = std::sync::Arc::new(sklad_storage::fs::Root::new(dir.path().to_path_buf()).unwrap());
    let index = {
        std::fs::create_dir_all(dir.path().join(".kb")).unwrap();
        std::fs::write(dir.path().join(".kb/framework.toml"), "version = 1\n").unwrap();
        std::sync::Arc::new(sklad_storage::kb::Kb::load(dir.path()).unwrap())
    };
    let mcp_service = rmcp::transport::streamable_http_server::StreamableHttpService::new(
        move || {
            Ok(sklad_tools::KbMcpHandler::new(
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

    let auth = AuthLayer::new(store);
    let router = sklad_server::router::build(
        auth.layer(mcp_service),
        sklad_server::router::RouterParts::default(),
    );

    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let _dir = dir;

    let resp = Client::new()
        .get(format!("http://{addr}/healthz"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn www_authenticate_header_present_on_401() {
    let server = spawn_authed_server().await;
    let client = Client::new();

    let init_req = jsonrpc(
        "initialize",
        Some(
            json!({"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "t", "version": "0.0.1"}}),
        ),
        Some(json!(1)),
    );

    let resp = client
        .post(&server.url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .json(&init_req)
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 401);
    let www_auth = resp
        .headers()
        .get("www-authenticate")
        .expect("WWW-Authenticate header must be present");
    assert_eq!(www_auth.to_str().unwrap(), r#"Bearer realm="kb-mcp""#);
}

#[tokio::test]
async fn wrong_scope_returns_jsonrpc_forbidden() {
    // kb_ping requires kb:read — issue a token with only kb:write
    let server = spawn_server_with_scopes(vec![Scope::KbWrite]).await;
    let client = Client::new();

    // 1. initialize (this works — it's MCP protocol, not a tool call)
    let init_req = jsonrpc(
        "initialize",
        Some(json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "0.0.1" }
        })),
        Some(json!(1)),
    );
    let (status, _resp, session_id) =
        post_rpc(&client, &server.url, &init_req, None, Some(&server.token)).await;
    assert_eq!(status, 200);
    let session_id = session_id.expect("session id");

    // 2. initialized notification
    let notif = jsonrpc("notifications/initialized", None, None);
    client
        .post(&server.url)
        .header("Content-Type", "application/json")
        .header("Mcp-Session-Id", &session_id)
        .header("Authorization", format!("Bearer {}", server.token))
        .json(&notif)
        .send()
        .await
        .unwrap();

    // 3. call kb_ping — should fail with -32001 forbidden
    let call_req = jsonrpc(
        "tools/call",
        Some(json!({ "name": "kb_ping" })),
        Some(json!(2)),
    );
    let (status, resp, _) = post_rpc(
        &client,
        &server.url,
        &call_req,
        Some(&session_id),
        Some(&server.token),
    )
    .await;

    // HTTP-level is 200 (the MCP session is valid), but JSON-RPC body has the error
    assert_eq!(status, 200);
    assert_eq!(resp["error"]["code"], -32001);
    let msg = resp["error"]["message"].as_str().unwrap();
    assert!(msg.contains("forbidden"), "expected 'forbidden' in: {msg}");
    assert!(msg.contains("kb:read"), "expected 'kb:read' in: {msg}");
}
