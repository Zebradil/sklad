//! Snapshot tests for the v1 mutating MCP tools (sub-plan 07).

use std::sync::{Arc, Mutex};

use kbmcp_auth::{Scope, Scopes, TokenStore};
use kbmcp_domain::policy::PolicyConfig;
use kbmcp_domain::templates::Templates;
use kbmcp_server::auth_layer::AuthLayer;
use kbmcp_storage::fs::Root;
use kbmcp_storage::git::Repo;
use kbmcp_storage::index::Index;
use kbmcp_storage::write::WritePipeline;
use kbmcp_tools::write::WriteCtx;
use reqwest::Client;
use serde_json::{Value, json};
use tower::Layer;

struct TestServer {
    url: String,
    token: String,
    session_id: String,
    client: Client,
    _dir: tempfile::TempDir,
    kb_dir: std::path::PathBuf,
}

async fn spawn() -> TestServer {
    let dir = tempfile::tempdir().unwrap();
    let auth_db = dir.path().join("auth.sqlite");
    let kb_dir = dir.path().join("know");
    seed_kb(&kb_dir);

    let store = TokenStore::open(&auth_db).await.unwrap();
    store.migrate().await.unwrap();
    let issued = store
        .issue(
            "write-tools-test",
            Scopes::new(vec![Scope::KbRead, Scope::KbWrite]),
        )
        .await
        .unwrap();

    let root = Arc::new(Root::new(kb_dir.clone()).unwrap());
    let index = Arc::new(Index::open_in_memory().await.unwrap());
    kbmcp_storage::reindex::full_reindex(&root, &index)
        .await
        .unwrap();

    let raw_repo = Repo::open_or_init(root.path()).unwrap();
    {
        let sig = git2::Signature::now("test", "test@example.com").unwrap();
        raw_repo
            .commit_change(std::path::Path::new("templates/daily.md"), "init", &sig)
            .unwrap();
    }
    let pipeline = WritePipeline::new(
        (*root).clone(),
        Arc::new(Mutex::new(raw_repo)),
        (*index).clone(),
        PolicyConfig::default(),
        "kb-mcp".to_owned(),
        "noreply@example.com".to_owned(),
    );
    let templates = Arc::new(Templates::load(root.path()));
    let write_ctx = WriteCtx::new(
        pipeline,
        Arc::clone(&index),
        Arc::clone(&root),
        templates,
        "UTC".to_owned(),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let ct = tokio_util::sync::CancellationToken::new();
    let server_version = kbmcp_tools::version().to_owned();
    let r2 = Arc::clone(&root);
    let i2 = Arc::clone(&index);
    let wc = write_ctx.clone();
    let mcp_service = rmcp::transport::streamable_http_server::StreamableHttpService::new(
        move || {
            Ok(kbmcp_tools::KbMcpHandler::new_with_write(
                server_version.clone(),
                Arc::clone(&r2),
                Arc::clone(&i2),
                wc.clone(),
                None,
            ))
        },
        rmcp::transport::streamable_http_server::session::local::LocalSessionManager::default()
            .into(),
        rmcp::transport::streamable_http_server::StreamableHttpServerConfig::default()
            .with_cancellation_token(ct.child_token()),
    );

    let auth = AuthLayer::new(store);
    let router = axum::Router::new().nest_service("/mcp", auth.layer(mcp_service));
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let url = format!("http://{addr}/mcp");
    let client = Client::new();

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
    let session_id = session_id.expect("session id");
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
        kb_dir,
    }
}

fn seed_kb(kb_dir: &std::path::Path) {
    for sub in [
        "inbox",
        "projects",
        "people",
        "templates",
        "journal/2026/05",
    ] {
        std::fs::create_dir_all(kb_dir.join(sub)).unwrap();
    }
    std::fs::write(
        kb_dir.join("templates/daily.md"),
        "---\ntags: [journal]\n---\n\n# {{today}}\n\n## Tasks\n\n## Notes\n",
    )
    .unwrap();
    std::fs::write(
        kb_dir.join("projects/test-project.md"),
        "---\nstatus: active\ntags: [demo]\nstarted: 2026-05-14\n---\n\n# Test Project\n\n## Goal\n\nA fixture.\n\n## Tasks\n\n## Notes\n",
    )
    .unwrap();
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
            let d = data.trim();
            if !d.is_empty() {
                if let Ok(v) = serde_json::from_str::<Value>(d) {
                    return v;
                }
            }
        }
    }
    panic!("could not parse response:\n{text}");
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

    fn read_kb_file(&self, rel: &str) -> Option<String> {
        std::fs::read_to_string(self.kb_dir.join(rel)).ok()
    }
}

fn structured(resp: &Value) -> Value {
    if let Some(err) = resp.get("error") {
        return json!({ "error": err });
    }
    resp["result"]["structuredContent"].clone()
}

// --- inbox.capture ---

#[tokio::test]
async fn inbox_capture_writes_and_commits() {
    let server = spawn().await;
    let resp = server
        .call(
            "inbox.capture",
            json!({
                "title": "Hello",
                "body": "first note",
                "tags": ["quick"],
            }),
        )
        .await;
    let s = structured(&resp);
    assert!(!s["dry_run"].as_bool().unwrap());
    assert!(s["commit_sha"].as_str().unwrap().len() >= 40);
    let path = s["path"].as_str().unwrap();
    assert!(path.starts_with("inbox/"));
    let content = server.read_kb_file(path).unwrap();
    assert!(content.contains("first note"));
}

#[tokio::test]
async fn inbox_capture_dry_run_produces_diff_no_commit() {
    let server = spawn().await;
    let resp = server
        .call(
            "inbox.capture",
            json!({ "title": "dry", "body": "preview only", "dry_run": true }),
        )
        .await;
    let s = structured(&resp);
    assert!(s["dry_run"].as_bool().unwrap());
    assert!(s["commit_sha"].is_null());
    assert!(s["diff"].as_str().unwrap().contains("preview only"));
}

// --- tasks.create / tasks.update / tasks.complete ---

#[tokio::test]
async fn tasks_lifecycle_create_update_complete() {
    let server = spawn().await;

    let create = server
        .call(
            "tasks.create",
            json!({
                "parent": { "kind": "project", "slug": "test-project" },
                "text": "design the new flow",
                "due": "2026-06-01",
                "priority": "high",
                "tags": ["focus"],
            }),
        )
        .await;
    let s = structured(&create);
    let id_marker = s["id_marker"].as_str().unwrap().to_owned();
    assert!(s["commit_sha"].as_str().unwrap().len() >= 40);
    let file = server.read_kb_file("projects/test-project.md").unwrap();
    assert!(file.contains(&id_marker));

    // sha of file for update.
    let sha = git_blob_sha(&file);
    let update = server
        .call(
            "tasks.update",
            json!({
                "id_marker": id_marker,
                "patch": { "due": "2026-07-01" },
                "expected_sha": sha,
            }),
        )
        .await;
    let s = structured(&update);
    assert!(s["commit_sha"].as_str().unwrap().len() >= 40);
    let updated = server.read_kb_file("projects/test-project.md").unwrap();
    assert!(updated.contains("📅 2026-07-01"));

    let sha2 = git_blob_sha(&updated);
    let complete = server
        .call(
            "tasks.complete",
            json!({
                "id_marker": id_marker,
                "expected_sha": sha2,
                "done_date": "2026-05-20",
            }),
        )
        .await;
    let s = structured(&complete);
    assert!(s["commit_sha"].as_str().unwrap().len() >= 40);
    let after = server.read_kb_file("projects/test-project.md").unwrap();
    assert!(after.contains("✅ 2026-05-20"));
    assert!(after.contains("- [x]"));
}

#[tokio::test]
async fn tasks_update_stale_sha_conflicts() {
    let server = spawn().await;
    let create = server
        .call(
            "tasks.create",
            json!({
                "parent": { "kind": "project", "slug": "test-project" },
                "text": "thing to do",
            }),
        )
        .await;
    let id_marker = structured(&create)["id_marker"]
        .as_str()
        .unwrap()
        .to_owned();

    let resp = server
        .call(
            "tasks.update",
            json!({
                "id_marker": id_marker,
                "patch": { "text": "renamed" },
                "expected_sha": "0000000000000000000000000000000000000000",
            }),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32002);
    assert_eq!(resp["error"]["data"]["reason"], "conflict");
}

// --- journal ---

#[tokio::test]
async fn journal_get_or_create_then_append() {
    let server = spawn().await;
    let created = server
        .call(
            "journal.get_or_create_today",
            json!({ "date": "2026-05-20" }),
        )
        .await;
    let s = structured(&created);
    assert!(s["commit_sha"].as_str().unwrap().len() >= 40);
    assert!(
        s["path"]
            .as_str()
            .unwrap()
            .ends_with("journal/2026/05/2026-05-20.md")
    );

    let appended = server
        .call(
            "journal.append",
            json!({ "date": "2026-05-20", "body": "morning reflection" }),
        )
        .await;
    let s = structured(&appended);
    assert!(s["commit_sha"].as_str().unwrap().len() >= 40);
    let after = server
        .read_kb_file("journal/2026/05/2026-05-20.md")
        .unwrap();
    assert!(after.contains("morning reflection"));
}

#[tokio::test]
async fn journal_append_creates_missing_day() {
    let server = spawn().await;
    // No get_or_create_today first; the day's month dir doesn't exist either.
    let appended = server
        .call(
            "journal.append",
            json!({ "date": "2026-07-15", "body": "today is a great boring day" }),
        )
        .await;
    let s = structured(&appended);
    assert!(s["commit_sha"].as_str().unwrap().len() >= 40);
    let path = "journal/2026/07/2026-07-15.md";
    let after = server.read_kb_file(path).unwrap();
    // Seeded from templates/daily.md and appended under ## Notes.
    assert!(after.contains("tags: [journal]"));
    assert!(after.contains("## Notes"));
    assert!(after.contains("today is a great boring day"));

    // A second append on the same day must not recreate the file (no Create
    // collision) and appends below the first note.
    let appended2 = server
        .call(
            "journal.append",
            json!({ "date": "2026-07-15", "body": "second note" }),
        )
        .await;
    let s2 = structured(&appended2);
    assert!(s2["commit_sha"].as_str().unwrap().len() >= 40);
    let after2 = server.read_kb_file(path).unwrap();
    assert!(after2.contains("today is a great boring day"));
    assert!(after2.contains("second note"));
    // Header appears exactly once → not recreated.
    assert_eq!(after2.matches("tags: [journal]").count(), 1);
}

#[tokio::test]
async fn journal_append_missing_day_with_expected_sha_conflicts() {
    let server = spawn().await;
    let resp = server
        .call(
            "journal.append",
            json!({
                "date": "2026-08-01",
                "body": "should not be written",
                "expected_sha": "0000000000000000000000000000000000000000",
            }),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32002);
    assert_eq!(resp["error"]["data"]["reason"], "conflict");
    // No file created.
    assert!(
        server
            .read_kb_file("journal/2026/08/2026-08-01.md")
            .is_none()
    );
}

#[tokio::test]
async fn journal_append_dry_run_missing_day_no_side_effects() {
    let server = spawn().await;
    let resp = server
        .call(
            "journal.append",
            json!({ "date": "2026-09-01", "body": "preview only", "dry_run": true }),
        )
        .await;
    let s = structured(&resp);
    assert!(s["dry_run"].as_bool().unwrap());
    assert!(s["commit_sha"].is_null());
    assert!(s["diff"].as_str().unwrap().contains("preview only"));
    // No filesystem side effects.
    assert!(
        server
            .read_kb_file("journal/2026/09/2026-09-01.md")
            .is_none()
    );
}

// --- projects ---

#[tokio::test]
async fn projects_create_then_update_status_then_done_archives() {
    let server = spawn().await;
    let created = server
        .call(
            "projects.create",
            json!({ "title": "New Initiative", "tags": ["q2"], "goal": "ship v1" }),
        )
        .await;
    let s = structured(&created);
    let path = s["path"].as_str().unwrap().to_owned();
    assert_eq!(path, "projects/new-initiative.md");

    let content = server.read_kb_file(&path).unwrap();
    let sha = git_blob_sha(&content);

    // status=done without confirm errors.
    let denied = server
        .call(
            "projects.update_status",
            json!({
                "slug": "new-initiative",
                "status": "done",
                "expected_sha": sha,
            }),
        )
        .await;
    assert_eq!(denied["error"]["code"], -32005);
    assert_eq!(denied["error"]["data"]["reason"], "confirm_required");

    // confirm: archive move.
    let ok = server
        .call(
            "projects.update_status",
            json!({
                "slug": "new-initiative",
                "status": "done",
                "expected_sha": sha,
                "confirm": true,
            }),
        )
        .await;
    let s = structured(&ok);
    assert_eq!(
        s["entity"]["archived_path"].as_str().unwrap(),
        "archive/projects/new-initiative.md"
    );
    assert!(
        server
            .read_kb_file("archive/projects/new-initiative.md")
            .is_some()
    );
    assert!(server.read_kb_file("projects/new-initiative.md").is_none());
}

#[tokio::test]
async fn projects_append_note_dry_run() {
    let server = spawn().await;
    let resp = server
        .call(
            "projects.append_note",
            json!({
                "slug": "test-project",
                "text": "a quick note",
                "dry_run": true,
            }),
        )
        .await;
    let s = structured(&resp);
    assert!(s["dry_run"].as_bool().unwrap());
    assert!(s["commit_sha"].is_null());
    assert!(s["diff"].as_str().unwrap().contains("a quick note"));
}

// --- people ---

#[tokio::test]
async fn people_create_then_append_note() {
    let server = spawn().await;
    let created = server
        .call(
            "people.create",
            json!({ "name": "Ada Lovelace", "tags": ["mentor"] }),
        )
        .await;
    let s = structured(&created);
    assert_eq!(s["path"].as_str().unwrap(), "people/ada-lovelace.md");

    let appended = server
        .call(
            "people.append_note",
            json!({ "slug": "ada-lovelace", "text": "Met for coffee" }),
        )
        .await;
    let s = structured(&appended);
    assert!(s["commit_sha"].as_str().unwrap().len() >= 40);
    let content = server.read_kb_file("people/ada-lovelace.md").unwrap();
    assert!(content.contains("Met for coffee"));
}

// --- stubs ---

#[tokio::test]
async fn stub_tools_return_not_implemented() {
    let server = spawn().await;
    let resp = server.call("kb.backlinks", json!({})).await;
    assert_eq!(resp["error"]["code"], -32000);
    assert_eq!(resp["error"]["data"]["reason"], "not_implemented");
    assert_eq!(resp["error"]["data"]["tool"], "kb.backlinks");
    assert_eq!(resp["error"]["data"]["planned_phase"], "post-launch");
}

fn git_blob_sha(content: &str) -> String {
    use sha1::{Digest, Sha1};
    let header = format!("blob {}\0", content.len());
    let mut hasher = Sha1::new();
    hasher.update(header.as_bytes());
    hasher.update(content.as_bytes());
    format!("{:x}", hasher.finalize())
}
