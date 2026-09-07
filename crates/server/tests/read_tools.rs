//! Snapshot tests for the v1 read-only MCP tools.
//!
//! These tests boot a real HTTP server pointing at the fixture KB at
//! `crates/storage/tests/fixtures/know-mini`, perform the MCP handshake with a
//! `kb:read` bearer token, then call each tool and snapshot the JSON-RPC
//! response (with volatile fields like `mtime` masked).

use std::sync::Arc;

use kbmcp_auth::{Scope, Scopes, TokenStore};
use kbmcp_server::auth_layer::AuthLayer;
use kbmcp_storage::fs::Root;
use kbmcp_storage::index::Index;
use reqwest::Client;
use serde_json::{Value, json};
use tower::Layer;

struct TestServer {
    url: String,
    token: String,
    session_id: String,
    client: Client,
    _dir: tempfile::TempDir,
}

fn fixture_path() -> std::path::PathBuf {
    // crates/server/tests/ → ../../storage/tests/fixtures/know-mini
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("storage")
        .join("tests")
        .join("fixtures")
        .join("know-mini")
}

async fn spawn_with_fixture() -> TestServer {
    let dir = tempfile::tempdir().unwrap();
    let auth_db = dir.path().join("auth.sqlite");

    let store = TokenStore::open(&auth_db).await.unwrap();
    store.migrate().await.unwrap();

    let issued = store
        .issue("read-tools-test", Scopes::new(vec![Scope::KbRead]))
        .await
        .unwrap();

    let root = Arc::new(Root::new(fixture_path()).unwrap());
    let index = Arc::new(Index::open_in_memory().await.unwrap());
    kbmcp_storage::reindex::full_reindex(&root, &index)
        .await
        .unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let ct = tokio_util::sync::CancellationToken::new();
    let server_version = kbmcp_tools::version().to_owned();
    let r2 = Arc::clone(&root);
    let i2 = Arc::clone(&index);
    let mcp_service = rmcp::transport::streamable_http_server::StreamableHttpService::new(
        move || {
            Ok(kbmcp_tools::KbMcpHandler::new(
                server_version.clone(),
                Arc::clone(&r2),
                Arc::clone(&i2),
                "UTC".to_owned(),
            ))
        },
        rmcp::transport::streamable_http_server::session::local::LocalSessionManager::default()
            .into(),
        rmcp::transport::streamable_http_server::StreamableHttpServerConfig::default()
            .with_cancellation_token(ct.child_token()),
    );

    let auth = AuthLayer::new(store);
    let router = kbmcp_server::router::build(
        auth.layer(mcp_service),
        kbmcp_server::router::RouterParts::default(),
    );

    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let url = format!("http://{addr}/mcp");
    let client = Client::new();

    // Handshake
    let init = jsonrpc(
        "initialize",
        Some(json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "snapshot-test", "version": "0.0.1" }
        })),
        Some(json!(1)),
    );
    let (_v, session_id) = post_rpc(&client, &url, &init, None, &issued.plaintext).await;
    let session_id = session_id.expect("session id from initialize");

    // initialized notification
    client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("Mcp-Session-Id", &session_id)
        .header("Authorization", format!("Bearer {}", issued.plaintext))
        .json(&jsonrpc("notifications/initialized", None, None))
        .send()
        .await
        .unwrap();

    TestServer {
        url,
        token: issued.plaintext,
        session_id,
        client,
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
    (parse_response(&text), sid)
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

impl TestServer {
    async fn call(&self, name: &str, args: Value) -> Value {
        let req = jsonrpc(
            "tools/call",
            Some(json!({ "name": name, "arguments": args })),
            Some(json!(99)),
        );
        let (resp, _) = post_rpc(
            &self.client,
            &self.url,
            &req,
            Some(&self.session_id),
            &self.token,
        )
        .await;
        resp
    }
}

/// Return just the `structuredContent` block of the tool result — that's the
/// stable shape we want to snapshot. Falls back to the full result for errors.
fn structured(resp: &Value) -> Value {
    if let Some(err) = resp.get("error") {
        return json!({ "error": err });
    }
    resp["result"]["structuredContent"].clone()
}

/// Mask volatile fields (mtime, score) for stable snapshots.
fn mask(v: &mut Value) {
    match v {
        Value::Object(map) => {
            for (k, val) in map.iter_mut() {
                if k == "mtime" {
                    *val = Value::String("<mtime>".into());
                } else if k == "score" {
                    *val = Value::String("<score>".into());
                } else if k == "snippet" {
                    // FTS5 snippets may include surrounding text; mask trailing/leading variance
                    *val = Value::String("<snippet>".into());
                } else {
                    mask(val);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                mask(item);
            }
        }
        _ => {}
    }
}

fn snap(resp: &Value) -> Value {
    let mut s = structured(resp);
    mask(&mut s);
    s
}

// --- kb_search ---

#[tokio::test]
async fn kb_search_returns_hits() {
    let server = spawn_with_fixture().await;
    let resp = server.call("kb_search", json!({"query": "rust"})).await;
    insta::assert_json_snapshot!("kb_search_rust", snap(&resp));
}

#[tokio::test]
async fn kb_search_with_kinds_filter() {
    let server = spawn_with_fixture().await;
    let resp = server
        .call("kb_search", json!({"query": "rust", "kinds": ["project"]}))
        .await;
    insta::assert_json_snapshot!("kb_search_rust_projects", snap(&resp));
}

#[tokio::test]
async fn kb_search_empty_query_invalid_args() {
    let server = spawn_with_fixture().await;
    let resp = server.call("kb_search", json!({"query": "   "})).await;
    assert_eq!(resp["error"]["code"], -32602);
    let data = &resp["error"]["data"];
    assert_eq!(data["field"], "query");
}

// --- kb_list ---

#[tokio::test]
async fn kb_list_projects_alias_expands() {
    let server = spawn_with_fixture().await;
    let resp = server.call("kb_list", json!({"kind": "project"})).await;
    insta::assert_json_snapshot!("kb_list_projects", snap(&resp));
}

#[tokio::test]
async fn kb_list_inbox_sorted_captured_desc() {
    let server = spawn_with_fixture().await;
    let resp = server.call("kb_list", json!({"kind": "inbox"})).await;
    insta::assert_json_snapshot!("kb_list_inbox", snap(&resp));
}

#[tokio::test]
async fn kb_list_with_status_filter() {
    let server = spawn_with_fixture().await;
    let resp = server
        .call("kb_list", json!({"kind": "project", "status": "active"}))
        .await;
    insta::assert_json_snapshot!("kb_list_projects_active", snap(&resp));
}

#[tokio::test]
async fn kb_kinds_lists_full_set() {
    let server = spawn_with_fixture().await;
    let resp = server.call("kb_kinds", json!({})).await;
    let kinds = &structured(&resp)["kinds"];
    let names: Vec<&str> = kinds
        .as_array()
        .unwrap()
        .iter()
        .map(|k| k["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec![
            "project",
            "project_dir",
            "task",
            "person",
            "area",
            "area_dir",
            "reference",
            "journal",
            "inbox",
            "template",
        ]
    );
    // `project` alias advertises its directory-form expansion.
    let project = kinds
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["name"] == "project")
        .unwrap();
    assert_eq!(project["expands_to"], json!(["project", "project_dir"]));
}

#[tokio::test]
async fn kb_list_rejects_unknown_kind() {
    let server = spawn_with_fixture().await;
    let resp = server.call("kb_list", json!({"kind": "bogus"})).await;
    // Unknown kind is rejected by the input schema (enum), not reachable code.
    assert!(
        resp.get("error").is_some(),
        "expected schema rejection: {resp}"
    );
}

#[tokio::test]
async fn kb_list_invalid_since() {
    let server = spawn_with_fixture().await;
    let resp = server
        .call("kb_list", json!({"kind": "project", "since": "notadate"}))
        .await;
    assert_eq!(resp["error"]["code"], -32602);
    assert_eq!(resp["error"]["data"]["field"], "since");
}

#[tokio::test]
async fn kb_list_pagination_no_duplicates() {
    let server = spawn_with_fixture().await;
    let mut paths: Vec<String> = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..10 {
        let mut args = json!({"kind": "project", "limit": 1});
        if let Some(c) = &cursor {
            args["cursor"] = json!(c);
        }
        let resp = server.call("kb_list", args).await;
        let s = structured(&resp);
        for item in s["items"].as_array().unwrap() {
            paths.push(item["path"].as_str().unwrap().to_owned());
        }
        cursor = s["next_cursor"].as_str().map(|s| s.to_owned());
        if cursor.is_none() {
            break;
        }
    }
    let mut sorted = paths.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), paths.len(), "duplicates in paginated list");
    assert!(!paths.is_empty(), "expected at least one project");
}

// --- kb_get ---

#[tokio::test]
async fn kb_get_by_path() {
    let server = spawn_with_fixture().await;
    let resp = server
        .call("kb_get", json!({"path": "projects/test-project.md"}))
        .await;
    insta::assert_json_snapshot!("kb_get_test_project", snap(&resp));
}

#[tokio::test]
async fn kb_get_by_kind_slug() {
    let server = spawn_with_fixture().await;
    let resp = server
        .call("kb_get", json!({"kind": "person", "slug": "jane-doe"}))
        .await;
    insta::assert_json_snapshot!("kb_get_jane_doe", snap(&resp));
}

#[tokio::test]
async fn kb_get_missing_returns_null() {
    let server = spawn_with_fixture().await;
    let resp = server
        .call("kb_get", json!({"path": "does/not/exist.md"}))
        .await;
    assert_eq!(structured(&resp), Value::Null);
}

// --- tasks_list_due ---

#[tokio::test]
async fn tasks_list_due_today_range() {
    let server = spawn_with_fixture().await;
    // The fixture has a task due 2026-05-14 in the journal entry — use Range
    // to make the snapshot independent of the wall clock.
    let resp = server
        .call(
            "tasks_list_due",
            json!({
                "scope": { "kind": "range", "from": "2026-05-14", "to": "2026-05-14" }
            }),
        )
        .await;
    insta::assert_json_snapshot!("tasks_due_range_2026_05_14", snap(&resp));
}

#[tokio::test]
async fn tasks_list_due_range_full_year() {
    let server = spawn_with_fixture().await;
    let resp = server
        .call(
            "tasks_list_due",
            json!({
                "scope": { "kind": "range", "from": "2026-01-01", "to": "2026-12-31" }
            }),
        )
        .await;
    insta::assert_json_snapshot!("tasks_due_range_2026", snap(&resp));
}

#[tokio::test]
async fn tasks_list_due_invalid_range() {
    let server = spawn_with_fixture().await;
    let resp = server
        .call(
            "tasks_list_due",
            json!({
                "scope": { "kind": "range", "from": "2026-06-01", "to": "2026-05-01" }
            }),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32602);
}

// --- journal_get_today ---

#[tokio::test]
async fn journal_get_today_explicit_date() {
    let server = spawn_with_fixture().await;
    let resp = server
        .call("journal_get_today", json!({"date": "2026-05-14"}))
        .await;
    insta::assert_json_snapshot!("journal_get_today_explicit", snap(&resp));
}

#[tokio::test]
async fn journal_get_today_missing_returns_null() {
    let server = spawn_with_fixture().await;
    let resp = server
        .call("journal_get_today", json!({"date": "1999-01-01"}))
        .await;
    assert_eq!(structured(&resp), Value::Null);
}

// --- people_get ---

#[tokio::test]
async fn people_get_by_slug() {
    let server = spawn_with_fixture().await;
    let resp = server.call("people_get", json!({"slug": "jane-doe"})).await;
    insta::assert_json_snapshot!("people_get_jane_slug", snap(&resp));
}

#[tokio::test]
async fn people_get_by_name_fuzzy() {
    let server = spawn_with_fixture().await;
    let resp = server.call("people_get", json!({"name": "Jane Doe"})).await;
    insta::assert_json_snapshot!("people_get_jane_fuzzy", snap(&resp));
}

#[tokio::test]
async fn people_get_no_match_returns_null() {
    let server = spawn_with_fixture().await;
    let resp = server
        .call("people_get", json!({"name": "Totally Unrelated Stranger"}))
        .await;
    assert_eq!(structured(&resp), Value::Null);
}

#[tokio::test]
async fn people_get_both_args_invalid() {
    let server = spawn_with_fixture().await;
    let resp = server
        .call(
            "people_get",
            json!({"slug": "jane-doe", "name": "Jane Doe"}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32602);
}

// --- inbox_list ---

#[tokio::test]
async fn inbox_list_default() {
    let server = spawn_with_fixture().await;
    let resp = server.call("inbox_list", json!({})).await;
    insta::assert_json_snapshot!("inbox_list_default", snap(&resp));
}
