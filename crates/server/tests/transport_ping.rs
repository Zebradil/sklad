use reqwest::Client;
use serde_json::{Value, json};

async fn spawn_server() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let ct = tokio_util::sync::CancellationToken::new();

    let server_version = kbmcp_tools::version().to_owned();
    let mcp_service = rmcp::transport::streamable_http_server::StreamableHttpService::new(
        move || Ok(kbmcp_tools::KbMcpHandler::new(server_version.clone())),
        rmcp::transport::streamable_http_server::session::local::LocalSessionManager::default()
            .into(),
        rmcp::transport::streamable_http_server::StreamableHttpServerConfig::default()
            .with_cancellation_token(ct.child_token()),
    );

    let router = axum::Router::new().nest_service("/mcp", mcp_service);

    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    format!("http://{addr}/mcp")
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
) -> (Value, Option<String>) {
    let mut req = client
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream");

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
            if !data.is_empty() {
                if let Ok(v) = serde_json::from_str::<Value>(data) {
                    return v;
                }
            }
        }
    }
    panic!("could not parse response as JSON or SSE:\n{text}");
}

#[tokio::test]
async fn mcp_handshake_and_ping() {
    let url = spawn_server().await;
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
    let (init_resp, session_id) = post_rpc(&client, &url, &init_req, None).await;
    let session_id = session_id.expect("server must return Mcp-Session-Id");

    assert_eq!(init_resp["jsonrpc"], "2.0");
    assert_eq!(init_resp["id"], 1);
    assert!(init_resp["result"]["capabilities"]["tools"].is_object());
    assert_eq!(init_resp["result"]["serverInfo"]["name"], "kb-mcp");

    // 2. notifications/initialized (no id — it's a notification)
    let notif = jsonrpc("notifications/initialized", None, None);
    client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Mcp-Session-Id", &session_id)
        .json(&notif)
        .send()
        .await
        .unwrap();

    // 3. tools/list
    let list_req = jsonrpc("tools/list", None, Some(json!(2)));
    let (list_resp, _) = post_rpc(&client, &url, &list_req, Some(&session_id)).await;

    assert_eq!(list_resp["id"], 2);
    let tools = list_resp["result"]["tools"]
        .as_array()
        .expect("tools array");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "kb.ping");

    // 4. tools/call — kb.ping
    let call_req = jsonrpc(
        "tools/call",
        Some(json!({ "name": "kb.ping" })),
        Some(json!(3)),
    );
    let (call_resp, _) = post_rpc(&client, &url, &call_req, Some(&session_id)).await;

    assert_eq!(call_resp["id"], 3);
    let content = &call_resp["result"]["content"][0];
    assert_eq!(content["type"], "text");
    let ping_body: Value = serde_json::from_str(content["text"].as_str().unwrap()).unwrap();
    assert_eq!(ping_body["ok"], true);
    assert!(ping_body["server_version"].as_str().is_some());
    assert!(ping_body["server_time"].as_str().is_some());

    // 5. unknown tool returns error
    let bad_call = jsonrpc(
        "tools/call",
        Some(json!({ "name": "no.such.tool" })),
        Some(json!(4)),
    );
    let (bad_resp, _) = post_rpc(&client, &url, &bad_call, Some(&session_id)).await;
    assert!(bad_resp.get("error").is_some() || bad_resp["result"]["isError"] == true);

    // 6. unknown method returns -32601
    let bad_method = jsonrpc("bogus/method", None, Some(json!(5)));
    let (method_resp, _) = post_rpc(&client, &url, &bad_method, Some(&session_id)).await;
    assert_eq!(method_resp["error"]["code"], -32601);
}

#[tokio::test]
async fn healthz_returns_200() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let ct = tokio_util::sync::CancellationToken::new();
    let server_version = kbmcp_tools::version().to_owned();
    let mcp_service = rmcp::transport::streamable_http_server::StreamableHttpService::new(
        move || Ok(kbmcp_tools::KbMcpHandler::new(server_version.clone())),
        rmcp::transport::streamable_http_server::session::local::LocalSessionManager::default()
            .into(),
        rmcp::transport::streamable_http_server::StreamableHttpServerConfig::default()
            .with_cancellation_token(ct.child_token()),
    );

    let router = axum::Router::new()
        .route(
            "/healthz",
            axum::routing::get(|| async { axum::http::StatusCode::OK }),
        )
        .nest_service("/mcp", mcp_service);

    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let resp = Client::new()
        .get(format!("http://{addr}/healthz"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}
