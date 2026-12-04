//! Snapshot tests for the v1 read-only MCP tools.
//!
//! These tests boot a real HTTP server pointing at the fixture KB at
//! `crates/server/tests/fixtures/know-mini`, perform the MCP handshake with a
//! `kb:read` bearer token, then call each tool and snapshot the JSON-RPC
//! response (with volatile fields like `mtime` masked).

use std::sync::Arc;

use reqwest::Client;
use serde_json::{Value, json};
use sklad_auth::{Scope, Scopes, TokenStore};
use sklad_server::auth_layer::AuthLayer;
use sklad_storage::fs::Root;
use sklad_storage::kb::Kb;
use tower::Layer;

struct TestServer {
    url: String,
    token: String,
    session_id: String,
    client: Client,
    _dir: tempfile::TempDir,
}

fn fixture_path() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/know-mini")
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
    let index = Arc::new(Kb::load(root.path()).unwrap());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let ct = tokio_util::sync::CancellationToken::new();
    let server_version = sklad_tools::version().to_owned();
    let r2 = Arc::clone(&root);
    let i2 = Arc::clone(&index);
    let mcp_service = rmcp::transport::streamable_http_server::StreamableHttpService::new(
        move || {
            Ok(sklad_tools::SkladHandler::new(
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
    let router = sklad_server::router::build(
        auth.layer(mcp_service),
        sklad_server::router::RouterParts::default(),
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
            if !data.is_empty()
                && let Ok(v) = serde_json::from_str::<Value>(data)
            {
                return v;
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
        // The fixture definition's kinds, in definition order.
        vec![
            "project",
            "ticket",
            "area",
            "reference",
            "person",
            "journal",
            "inbox",
        ]
    );
    assert_eq!(kinds[0]["label"], "Projects");
}

#[tokio::test]
async fn kb_list_rejects_unknown_kind() {
    let server = spawn_with_fixture().await;
    let resp = server.call("kb_list", json!({"kind": "bogus"})).await;
    // Unknown kind is checked against the definition at run time.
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

/// Archived notes stay out of search unless asked for.
#[tokio::test]
async fn kb_search_leaves_archived_notes_out_by_default() {
    let server = spawn_with_fixture().await;
    let paths = |resp: &Value| -> Vec<String> {
        structured(resp)["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["path"].as_str().unwrap().to_owned())
            .collect()
    };
    let resp = server.call("kb_search", json!({"query": "zeppelin"})).await;
    assert!(paths(&resp).is_empty(), "{resp}");
    let resp = server
        .call(
            "kb_search",
            json!({"query": "zeppelin", "include_archived": true}),
        )
        .await;
    assert_eq!(paths(&resp), ["archive/projects/retired-effort.md"]);
}

/// `status` matches each kind's own state field (`state` for tickets).
#[tokio::test]
async fn status_filters_use_the_kinds_state_field() {
    let server = spawn_with_fixture().await;
    let resp = server
        .call("kb_list", json!({"kind": "ticket", "status": "done"}))
        .await;
    let items = structured(&resp)["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 1, "{resp}");
    assert_eq!(items[0]["slug"], "2026-05-01_shipped-thing");

    let resp = server
        .call("kb_search", json!({"query": "shipped", "status": "done"}))
        .await;
    let items = structured(&resp)["items"].as_array().unwrap().clone();
    assert!(!items.is_empty(), "{resp}");
    assert!(items.iter().all(|h| h["kind"] == "ticket"), "{resp}");
}

#[tokio::test]
async fn kb_backlinks_accepts_a_note_title() {
    let server = spawn_with_fixture().await;
    let resp = server
        .call("kb_backlinks", json!({"target": "jane doe"}))
        .await;
    let s = structured(&resp);
    assert_eq!(s["target"], "people/jane-doe.md", "{resp}");
    // By title too, where the file name differs.
    let resp = server
        .call(
            "kb_backlinks",
            json!({"target": "The Rust Programming Language"}),
        )
        .await;
    assert_eq!(structured(&resp)["target"], "reference/books/rust-book.md");
    let s = structured(
        &server
            .call("kb_backlinks", json!({"target": "Jane Doe"}))
            .await,
    );
    assert!(
        s["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["path"] == "reference/rendering-showcase.md"),
        "{s}"
    );
}

// --- kb_read / kb_grep / kb_next ---

#[tokio::test]
async fn kb_read_returns_a_file_or_one_section() {
    let server = spawn_with_fixture().await;
    let raw = std::fs::read_to_string(fixture_path().join("projects/test-project.md")).unwrap();
    let whole = structured(
        &server
            .call("kb_read", json!({"path": "projects/test-project.md"}))
            .await,
    );
    assert_eq!(whole["content"], raw);
    assert_eq!(whole["lines"], json!([1, raw.lines().count()]));
    assert_eq!(whole["blob_sha"].as_str().unwrap().len(), 40);

    for section in ["#tasks", "Test Project > Tasks", "tasks"] {
        let s = structured(
            &server
                .call(
                    "kb_read",
                    json!({"path": "projects/test-project.md", "section": section}),
                )
                .await,
        );
        assert!(
            s["content"].as_str().unwrap().starts_with("## Tasks\n"),
            "{s}"
        );
        assert!(!s["content"].as_str().unwrap().contains("## Notes"), "{s}");
        assert_eq!(s["heading"], json!(["Test Project", "Tasks"]));
        assert_eq!(s["anchor"], "tasks");
        assert_eq!(s["blob_sha"], whole["blob_sha"]);
    }

    let resp = server
        .call(
            "kb_read",
            json!({"path": "projects/test-project.md", "section": "#nope"}),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32602, "{resp}");
}

/// `from_line` before the file or section starts means its start.
#[tokio::test]
async fn kb_read_clamps_from_line_to_the_start() {
    let server = spawn_with_fixture().await;
    let path = "projects/test-project.md";
    let read = |args: Value| {
        let server = &server;
        async move { structured(&server.call("kb_read", args).await) }
    };
    let whole = read(json!({ "path": path, "from_line": 0 })).await;
    assert_eq!(whole["lines"][0], 1, "{whole}");
    let section = read(json!({ "path": path, "section": "#tasks" })).await;
    let start = section["lines"][0].as_u64().unwrap();
    assert!(start > 2);
    let clamped = read(json!({ "path": path, "section": "#tasks", "from_line": 2 })).await;
    assert_eq!(clamped["lines"], section["lines"]);
    assert_eq!(clamped["content"], section["content"]);
}

/// Hidden and excluded paths read like missing files.
#[tokio::test]
async fn kb_read_refuses_paths_the_walk_skips() {
    let server = spawn_with_fixture().await;
    for path in [".kb/framework.toml", "../Cargo.toml", "projects/missing.md"] {
        let resp = server.call("kb_read", json!({"path": path})).await;
        assert_eq!(resp["error"]["code"], -32001, "{path}: {resp}");
    }
}

#[tokio::test]
async fn kb_grep_matches_lines_with_context_and_globs() {
    let server = spawn_with_fixture().await;
    let s = structured(
        &server
            .call(
                "kb_grep",
                json!({"pattern": "@due\\(2026-06-01\\)", "paths": ["projects/**"], "context": 1}),
            )
            .await,
    );
    let matches = s["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 3, "{s}");
    assert!(
        matches
            .iter()
            .all(|m| m["path"] == "projects/test-project.md")
    );
    assert_eq!(matches[0]["line"], 15);
    assert_eq!(matches[0]["before"], json!([""]));
    assert_eq!(s["truncated"], false);

    let s = structured(
        &server
            .call("kb_grep", json!({"pattern": "(?i)TASKS", "max_matches": 1}))
            .await,
    );
    assert_eq!(s["matches"].as_array().unwrap().len(), 1);
    assert_eq!(s["truncated"], true);

    let resp = server.call("kb_grep", json!({"pattern": "("})).await;
    assert_eq!(resp["error"]["code"], -32602, "{resp}");
}

#[tokio::test]
async fn kb_next_lists_open_tasks_by_bucket() {
    let server = spawn_with_fixture().await;
    let s = structured(&server.call("kb_next", json!({"today": "2026-05-14"})).await);
    assert_eq!(s["today"], "2026-05-14");
    let tasks = s["tasks"].as_array().unwrap();
    let bucket = |text: &str| {
        tasks
            .iter()
            .find(|t| t["text"] == text)
            .map(|t| t["bucket"].clone())
    };
    assert_eq!(bucket("Review PR #42"), Some(json!("today")), "{s}");
    assert_eq!(
        bucket("Working on storage layer"),
        Some(json!("in-progress"))
    );
    assert_eq!(bucket("Set up the project"), None, "done tasks stay out");

    let s = structured(
        &server
            .call(
                "kb_next",
                json!({"today": "2026-05-14", "in": "projects/test-project.md"}),
            )
            .await,
    );
    let tasks = s["tasks"].as_array().unwrap();
    assert!(
        tasks
            .iter()
            .all(|t| t["path"] == "projects/test-project.md"),
        "{s}"
    );
}

/// Write tools need `kb:write`; this server's token has `kb:read` only.
#[tokio::test]
async fn a_read_token_cannot_write() {
    let server = spawn_with_fixture().await;
    for (tool, args) in [
        (
            "kb_edit",
            json!({ "path": "projects/test-project.md", "edits": [{ "old_str": "Goal", "new_str": "x" }] }),
        ),
        ("kb_create", json!({ "kind": "project", "title": "Nope" })),
    ] {
        let resp = server.call(tool, args).await;
        assert_eq!(resp["error"]["code"], -32001, "{tool}: {resp}");
        assert!(
            resp["error"]["message"]
                .as_str()
                .unwrap()
                .contains("requires scope kb:write"),
            "{resp}"
        );
    }
}
