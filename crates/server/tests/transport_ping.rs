use reqwest::Client;
use serde_json::{Value, json};
use sklad_auth::{Scope, Scopes, TokenStore};
use sklad_server::auth_layer::AuthLayer;
use tower::Layer;

struct TestServer {
    url: String,
    token: String,
    _dir: tempfile::TempDir,
}

async fn spawn_server() -> TestServer {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("auth.sqlite");
    let store = TokenStore::open(&db_path).await.unwrap();
    store.migrate().await.unwrap();

    let issued = store
        .issue("test-token", Scopes::new(vec![Scope::KbRead]))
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

    let auth = AuthLayer::new(store);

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
    bearer: &str,
) -> (Value, Option<String>) {
    let mut req = client
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Authorization", format!("Bearer {bearer}"));

    if let Some(sid) = session_id {
        req = req.header("Mcp-Session-Id", sid);
    }

    let resp = req.json(body).send().await.unwrap();
    let sid = resp
        .headers()
        .get("Mcp-Session-Id")
        .map(|v| v.to_str().unwrap().to_owned());
    let text = resp.text().await.unwrap();
    let json = parse_response(&text);
    (json, sid)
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

#[tokio::test]
async fn mcp_handshake_and_ping() {
    let server = spawn_server().await;
    let client = Client::new();

    // 1. initialize
    let init_req = jsonrpc(
        "initialize",
        Some(json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "test-client", "version": "0.0.1" }
        })),
        Some(json!(1)),
    );
    let (init_resp, session_id) =
        post_rpc(&client, &server.url, &init_req, None, &server.token).await;
    let session_id = session_id.expect("server must return Mcp-Session-Id");

    assert_eq!(init_resp["jsonrpc"], "2.0");
    assert_eq!(init_resp["id"], 1);
    assert!(init_resp["result"]["capabilities"]["tools"].is_object());
    assert_eq!(init_resp["result"]["serverInfo"]["name"], "kb-mcp");

    // 2. notifications/initialized (no id — it's a notification)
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

    // 3. tools/list
    let list_req = jsonrpc("tools/list", None, Some(json!(2)));
    let (list_resp, _) = post_rpc(
        &client,
        &server.url,
        &list_req,
        Some(&session_id),
        &server.token,
    )
    .await;

    assert_eq!(list_resp["id"], 2);
    let tools = list_resp["result"]["tools"]
        .as_array()
        .expect("tools array");
    // Derived from the registry so adding a tool cannot leave this stale.
    let registered = sklad_tools::READ_TOOLS.len()
        + sklad_tools::WRITE_TOOLS.len()
        + sklad_tools::ADMIN_TOOLS.len();
    assert_eq!(tools.len(), registered);
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    for name in [
        "kb_ping",
        "kb_search",
        "kb_read",
        "kb_grep",
        "kb_next",
        "kb_edit",
    ] {
        assert!(names.contains(&name), "{name} missing from {names:?}");
    }

    // 4. tools/call — kb_ping
    let call_req = jsonrpc(
        "tools/call",
        Some(json!({ "name": "kb_ping" })),
        Some(json!(3)),
    );
    let (call_resp, _) = post_rpc(
        &client,
        &server.url,
        &call_req,
        Some(&session_id),
        &server.token,
    )
    .await;

    assert_eq!(call_resp["id"], 3);
    // structured() populates both content[0] (text-encoded JSON) and structuredContent.
    let content = &call_resp["result"]["content"][0];
    assert_eq!(content["type"], "text");
    let ping_body: Value = serde_json::from_str(content["text"].as_str().unwrap()).unwrap();
    assert_eq!(ping_body["ok"], true);
    assert!(ping_body["server_version"].as_str().is_some());
    assert!(ping_body["server_time"].as_str().is_some());

    let structured = &call_resp["result"]["structuredContent"];
    assert_eq!(structured["ok"], true);
    assert!(structured["server_version"].as_str().is_some());
    assert!(structured["server_time"].as_str().is_some());

    // 5. unknown tool returns error
    let bad_call = jsonrpc(
        "tools/call",
        Some(json!({ "name": "no.such.tool" })),
        Some(json!(4)),
    );
    let (bad_resp, _) = post_rpc(
        &client,
        &server.url,
        &bad_call,
        Some(&session_id),
        &server.token,
    )
    .await;
    assert!(bad_resp.get("error").is_some() || bad_resp["result"]["isError"] == true);

    // 6. unknown method returns -32601
    let bad_method = jsonrpc("bogus/method", None, Some(json!(5)));
    let (method_resp, _) = post_rpc(
        &client,
        &server.url,
        &bad_method,
        Some(&session_id),
        &server.token,
    )
    .await;
    assert_eq!(method_resp["error"]["code"], -32601);
}

#[tokio::test]
async fn healthz_returns_200() {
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
