//! Snapshot tests for the v1 mutating MCP tools (sub-plan 07).

use std::sync::{Arc, Mutex};

use kbmcp_auth::{Scope, Scopes, ShareStore, TokenStore};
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
    spawn_with(|_| {}).await
}

/// `extra` runs after the default seeding and before the server boots, so a
/// test can swap a template (`Templates` is cached at boot).
async fn spawn_with(extra: impl FnOnce(&std::path::Path)) -> TestServer {
    let dir = tempfile::tempdir().unwrap();
    let auth_db = dir.path().join("auth.sqlite");
    let kb_dir = dir.path().join("know");
    seed_kb(&kb_dir);
    extra(&kb_dir);

    let store = TokenStore::open(&auth_db).await.unwrap();
    store.migrate().await.unwrap();
    let shares = ShareStore::open(&auth_db).await.unwrap();
    shares.migrate().await.unwrap();
    let issued = store
        .issue(
            "write-tools-test",
            Scopes::new(vec![Scope::KbRead, Scope::KbWrite, Scope::KbAdmin]),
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
    let share_ctx = kbmcp_tools::share::ShareCtx {
        store: shares.clone(),
        public_base_url: "https://kb.example.test".to_owned(),
    };
    let mcp_service = rmcp::transport::streamable_http_server::StreamableHttpService::new(
        move || {
            Ok(kbmcp_tools::KbMcpHandler::new_with_write(
                server_version.clone(),
                Arc::clone(&r2),
                Arc::clone(&i2),
                wc.clone(),
                None,
            )
            .with_shares(share_ctx.clone()))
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

/// `share_create` → `share_list` → `share_revoke` over the MCP transport.
/// The registry writes must leave the working tree and git history untouched.
#[tokio::test]
async fn share_tools_mint_list_and_revoke() {
    let server = spawn().await;

    let created = server
        .call(
            "share_create",
            json!({ "path": "projects/test-project", "label": "sent to Jane" }),
        )
        .await;
    let created = &created["result"]["structuredContent"];
    let id = created["id"].as_str().expect("minted id");
    assert_eq!(created["path"], "projects/test-project.md");
    assert_eq!(
        created["url"],
        format!("https://kb.example.test/s/{id}"),
        "url is built from the configured public base"
    );
    assert_eq!(created["label"], "sent to Jane");
    assert!(created["last_used_at"].is_null());

    // A second mint of the same page is an independent link.
    let second = server
        .call("share_create", json!({ "path": "projects/test-project" }))
        .await;
    let second_id = second["result"]["structuredContent"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(second_id, id);

    let listed = server.call("share_list", json!({})).await;
    let links = listed["result"]["structuredContent"]["links"]
        .as_array()
        .expect("links array");
    assert_eq!(links.len(), 2);

    let revoked = server.call("share_revoke", json!({ "id": id })).await;
    assert_eq!(revoked["result"]["structuredContent"]["revoked"], true);
    // Revoking twice is not an error.
    let again = server.call("share_revoke", json!({ "id": id })).await;
    assert_eq!(again["result"]["structuredContent"]["revoked"], false);

    let live = server.call("share_list", json!({})).await;
    let live = live["result"]["structuredContent"]["links"]
        .as_array()
        .unwrap();
    assert_eq!(live.len(), 1, "revoked links are hidden by default");
    assert_eq!(live[0]["id"], second_id.as_str());

    let all = server
        .call("share_list", json!({ "include_revoked": true }))
        .await;
    assert_eq!(
        all["result"]["structuredContent"]["links"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "the revoked row survives as the record of what was shared"
    );

    // Minting touched neither the working tree nor git history.
    assert!(
        !server.kb_dir.join("projects/test-project.md").exists()
            || server
                .read_kb_file("projects/test-project.md")
                .is_some_and(|c| !c.contains("share")),
        "sharing must not edit the page"
    );
}

#[tokio::test]
async fn share_create_rejects_a_path_outside_the_kb() {
    let server = spawn().await;
    for path in ["../../etc/passwd", "projects/does-not-exist", ""] {
        let resp = server.call("share_create", json!({ "path": path })).await;
        assert!(
            resp["error"]["code"] == -32602,
            "{path} should be rejected as invalid args: {resp}"
        );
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
    // Shaped like a real Obsidian template: `tags` hardcoded to an empty list,
    // a Templater date token, and no `{{tags}}` placeholder at all.
    std::fs::write(
        kb_dir.join("templates/reference.md"),
        "---\ntags: []\nsource:\ncreated: {{date:YYYY-MM-DD}}\n---\n\n# {{title}}\n",
    )
    .unwrap();
    // The shape from issue #15: `## Goal` and `## Tasks` headings, but no
    // `{{goal}}` / `{{initial_tasks}}` placeholder to carry the arguments in.
    std::fs::write(
        kb_dir.join("templates/project.md"),
        "---\nstatus: active\ntags: []\nstarted: {{date:YYYY-MM-DD}}\n---\n\n# {{title}}\n\n## Goal\n\n## Tasks\n\n- [ ]\n\n## Notes\n",
    )
    .unwrap();
    std::fs::write(
        kb_dir.join("templates/person.md"),
        "---\ntags: []\n---\n\n# {{name}}\n\n## Notes\n",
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
            if !d.is_empty()
                && let Ok(v) = serde_json::from_str::<Value>(d)
            {
                return v;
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

    async fn list_tools(&self) -> Value {
        let req = jsonrpc("tools/list", Some(json!({})), Some(json!(98)));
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

fn structured(resp: &Value) -> Value {
    if let Some(err) = resp.get("error") {
        return json!({ "error": err });
    }
    resp["result"]["structuredContent"].clone()
}

// --- inbox_capture ---

#[tokio::test]
async fn inbox_capture_writes_and_commits() {
    let server = spawn().await;
    let resp = server
        .call(
            "inbox_capture",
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
            "inbox_capture",
            json!({ "title": "dry", "body": "preview only", "dry_run": true }),
        )
        .await;
    let s = structured(&resp);
    assert!(s["dry_run"].as_bool().unwrap());
    assert!(s["commit_sha"].is_null());
    assert!(s["diff"].as_str().unwrap().contains("preview only"));
}

// --- tasks_create / tasks_update / tasks_complete ---

#[tokio::test]
async fn tasks_lifecycle_create_update_complete() {
    let server = spawn().await;

    let create = server
        .call(
            "tasks_create",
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
            "tasks_update",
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
            "tasks_complete",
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
            "tasks_create",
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
            "tasks_update",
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
            "journal_get_or_create_today",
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
            "journal_append",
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
            "journal_append",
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
            "journal_append",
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
            "journal_append",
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
            "journal_append",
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
            "projects_create",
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
            "projects_update_status",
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
            "projects_update_status",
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

/// Regression for issue #15: a template without `{{goal}}` /
/// `{{initial_tasks}}` used to swallow both arguments silently.
#[tokio::test]
async fn projects_create_keeps_goal_and_tasks_a_template_ignores() {
    let server = spawn().await;
    server
        .call(
            "projects_create",
            json!({
                "title": "Templated",
                "goal": "ship v1",
                "initial_tasks": [{ "text": "first step" }],
            }),
        )
        .await;

    let body = server.read_kb_file("projects/templated.md").unwrap();
    assert!(body.contains("## Goal\n\nship v1\n"), "{body}");
    assert!(body.contains("- [ ] first step"), "{body}");
    // The template's empty checkbox placeholder is gone, not left above the
    // real task.
    assert!(!body.contains("\n- [ ]\n"), "{body}");
}

/// The mirror of the regression above: a template that *does* carry the
/// placeholders must not have the same values forced in a second time.
#[tokio::test]
async fn projects_create_does_not_duplicate_what_a_template_places() {
    let server = spawn_with(|kb| {
        std::fs::write(
            kb.join("templates/project.md"),
            "---\nstatus: active\ntags: []\n---\n\n# {{title}}\n\n## Goal\n\n{{ goal }}\n\n## Tasks\n\n{{initial_tasks}}\n## Notes\n",
        )
        .unwrap();
    })
    .await;
    server
        .call(
            "projects_create",
            json!({
                "title": "Placeheld",
                "goal": "ship v1",
                "initial_tasks": [{ "text": "first step" }],
            }),
        )
        .await;

    let body = server.read_kb_file("projects/placeheld.md").unwrap();
    assert_eq!(body.matches("## Goal").count(), 1, "{body}");
    assert_eq!(body.matches("ship v1").count(), 1, "{body}");
    assert_eq!(body.matches("first step").count(), 1, "{body}");
}

/// A heading spelled the way the readers in `structured.rs` accept it is
/// filled in place rather than shadowed by an appended duplicate.
#[tokio::test]
async fn projects_create_fills_an_alias_goal_heading() {
    let server = spawn_with(|kb| {
        std::fs::write(
            kb.join("templates/project.md"),
            "---\nstatus: active\ntags: []\n---\n\n# {{title}}\n\n## Goals\n\n## Notes\n",
        )
        .unwrap();
    })
    .await;
    server
        .call(
            "projects_create",
            json!({ "title": "Aliased", "goal": "ship v1" }),
        )
        .await;

    let body = server.read_kb_file("projects/aliased.md").unwrap();
    assert_eq!(body.matches("## Goal").count(), 1, "{body}");
    assert!(body.contains("## Goals\n\nship v1\n"), "{body}");
}

#[tokio::test]
async fn people_create_rejects_a_birthday_that_is_not_a_date() {
    let server = spawn().await;
    let resp = server
        .call(
            "people_create",
            json!({ "name": "Ada Lovelace", "birthday": "December 10" }),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32602, "{resp}");
    assert!(server.read_kb_file("people/ada-lovelace.md").is_none());
}

#[tokio::test]
async fn people_create_keeps_a_birthday_the_template_ignores() {
    let server = spawn().await;
    server
        .call(
            "people_create",
            json!({ "name": "Ada Lovelace", "birthday": "1815-12-10" }),
        )
        .await;
    let body = server.read_kb_file("people/ada-lovelace.md").unwrap();
    assert!(body.contains("birthday: \"1815-12-10\""), "{body}");
}

#[tokio::test]
async fn projects_append_note_dry_run() {
    let server = spawn().await;
    let resp = server
        .call(
            "projects_append_note",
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

fn seed_folder_project(kb_dir: &std::path::Path) {
    std::fs::create_dir_all(kb_dir.join("projects/big")).unwrap();
    std::fs::write(
        kb_dir.join("projects/big/index.md"),
        "---\nstatus: active\ntags: []\nstarted: 2026-05-14\n---\n\n# Big\n\n## Notes\n",
    )
    .unwrap();
    std::fs::write(kb_dir.join("projects/big/notes.md"), "# Notes page\n").unwrap();
}

#[tokio::test]
async fn folder_project_takes_notes_and_status_in_its_index() {
    let server = spawn_with(seed_folder_project).await;
    let resp = server
        .call(
            "projects_append_note",
            json!({ "slug": "big", "text": "folder note" }),
        )
        .await;
    assert_eq!(structured(&resp)["path"], "projects/big/index.md");
    let index = server.read_kb_file("projects/big/index.md").unwrap();
    assert!(index.contains("folder note"), "{index}");

    let resp = server
        .call(
            "projects_update_status",
            json!({ "slug": "big", "status": "paused", "expected_sha": git_blob_sha(&index) }),
        )
        .await;
    assert_eq!(structured(&resp)["path"], "projects/big/index.md");
    let index = server.read_kb_file("projects/big/index.md").unwrap();
    assert!(index.contains("status: paused"), "{index}");
}

#[tokio::test]
async fn folder_project_refuses_archive_and_duplicate_create() {
    let server = spawn_with(seed_folder_project).await;
    let index = server.read_kb_file("projects/big/index.md").unwrap();
    let resp = server
        .call(
            "projects_update_status",
            json!({
                "slug": "big",
                "status": "done",
                "confirm": true,
                "expected_sha": git_blob_sha(&index),
            }),
        )
        .await;
    assert!(resp.get("error").is_some(), "{resp}");
    assert!(server.read_kb_file("projects/big/notes.md").is_some());

    let resp = server
        .call("projects_create", json!({ "title": "Big", "slug": "big" }))
        .await;
    assert!(resp.get("error").is_some(), "{resp}");
    assert!(server.read_kb_file("projects/big.md").is_none());
}

// --- people ---

#[tokio::test]
async fn people_create_then_append_note() {
    let server = spawn().await;
    let created = server
        .call(
            "people_create",
            json!({ "name": "Ada Lovelace", "tags": ["mentor"] }),
        )
        .await;
    let s = structured(&created);
    assert_eq!(s["path"].as_str().unwrap(), "people/ada-lovelace.md");

    let appended = server
        .call(
            "people_append_note",
            json!({ "slug": "ada-lovelace", "text": "Met for coffee" }),
        )
        .await;
    let s = structured(&appended);
    assert!(s["commit_sha"].as_str().unwrap().len() >= 40);
    let content = server.read_kb_file("people/ada-lovelace.md").unwrap();
    assert!(content.contains("Met for coffee"));
}

// --- tools/list schema hygiene ---

#[tokio::test]
async fn advertised_tool_schemas_have_no_ref_or_defs() {
    // Claude.ai's connector does not resolve JSON-Schema `$defs`/`$ref`; the
    // server inlines them in `list_tools`. Guard that every advertised tool
    // ships a fully self-contained inputSchema.
    let server = spawn().await;
    let resp = server.list_tools().await;
    let tools = resp["result"]["tools"]
        .as_array()
        .expect("tools/list must return a tools array");
    assert!(!tools.is_empty(), "expected a non-empty tool list");

    // Structural check: a `$ref`/`$defs` *key* anywhere (not a mention in some
    // description string) is the failure.
    fn find_ref_key(v: &Value) -> bool {
        match v {
            Value::Object(map) => {
                if map.contains_key("$ref") || map.contains_key("$defs") {
                    return true;
                }
                map.values().any(find_ref_key)
            }
            Value::Array(arr) => arr.iter().any(find_ref_key),
            _ => false,
        }
    }

    for tool in tools {
        let name = tool["name"].as_str().unwrap_or("<unknown>");
        for field in ["inputSchema", "outputSchema"] {
            if let Some(schema) = tool.get(field) {
                assert!(
                    !find_ref_key(schema),
                    "tool `{name}` {field} still contains a $ref/$defs key:\n{}",
                    serde_json::to_string_pretty(schema).unwrap()
                );
            }
        }
    }
}

#[tokio::test]
async fn tools_list_carries_cache_hints() {
    // Protocol 2026-07-28 clients (Claude Code) reject a tools/list result
    // without a numeric `ttlMs` and a `cacheScope` of "public"/"private".
    // rmcp strips the hints for peers that negotiated an older version, so the
    // request has to declare 2026-07-28 in its own `_meta`.
    let server = spawn().await;
    let req = jsonrpc(
        "tools/list",
        Some(json!({ "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {}
        } })),
        Some(json!(99)),
    );
    let resp = server
        .client
        .post(&server.url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", "2026-07-28")
        .header("Mcp-Method", "tools/list")
        .header("Authorization", format!("Bearer {}", server.token))
        .json(&req)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let resp = parse_response(&resp);
    let result = &resp["result"];
    assert!(
        result["ttlMs"].is_u64(),
        "ttlMs must be a number: {} {}",
        result["ttlMs"],
        resp
    );
    assert!(
        matches!(result["cacheScope"].as_str(), Some("public" | "private")),
        "cacheScope must be public|private: {}",
        result["cacheScope"]
    );
}

// --- areas ---

#[tokio::test]
async fn areas_create_append_note_then_archive() {
    let server = spawn().await;
    let created = server
        .call(
            "areas_create",
            json!({ "title": "Health", "tags": ["life"] }),
        )
        .await;
    let s = structured(&created);
    assert_eq!(s["path"].as_str().unwrap(), "areas/health.md");
    assert!(s["commit_sha"].as_str().unwrap().len() >= 40);

    let appended = server
        .call(
            "areas_append_note",
            json!({ "slug": "health", "text": "Started running" }),
        )
        .await;
    assert!(structured(&appended)["commit_sha"].as_str().unwrap().len() >= 40);
    let content = server.read_kb_file("areas/health.md").unwrap();
    assert!(content.contains("Started running"));

    // Archiving requires confirm.
    let sha = git_blob_sha(&content);
    let no_confirm = server
        .call(
            "areas_update_status",
            json!({ "slug": "health", "status": "done", "expected_sha": sha }),
        )
        .await;
    assert_eq!(no_confirm["error"]["code"], -32005);

    let archived = server
        .call(
            "areas_update_status",
            json!({ "slug": "health", "status": "done", "expected_sha": sha, "confirm": true }),
        )
        .await;
    let s = structured(&archived);
    assert_eq!(s["entity"]["status"], "done");
    assert!(server.read_kb_file("areas/health.md").is_none());
    assert!(server.read_kb_file("archive/areas/health.md").is_some());
}

// --- reference ---

#[tokio::test]
async fn reference_create_nested_then_append_note() {
    let server = spawn().await;
    let created = server
        .call(
            "reference_create",
            json!({ "title": "The Rust Book", "slug": "books/rust-book" }),
        )
        .await;
    let s = structured(&created);
    assert_eq!(s["path"].as_str().unwrap(), "reference/books/rust-book.md");

    let appended = server
        .call(
            "reference_append_note",
            json!({ "slug": "books/rust-book", "text": "Chapter 4 on ownership" }),
        )
        .await;
    assert!(structured(&appended)["commit_sha"].as_str().unwrap().len() >= 40);
    let content = server.read_kb_file("reference/books/rust-book.md").unwrap();
    assert!(content.contains("Chapter 4 on ownership"));
}

/// A whole note in one call: the body lands verbatim under the title, and the
/// caller's tags survive a template that hardcodes `tags: []`.
#[tokio::test]
async fn reference_create_writes_body_and_tags_in_one_commit() {
    let server = spawn().await;
    server
        .call(
            "reference_create",
            json!({
                "title": "Build from a drv path",
                "slug": "nix/build-from-drv-path",
                "tags": ["nix", "cli"],
                "body": "## Why it does nothing\n\nA `.drv` is itself a store path.\n",
            }),
        )
        .await;

    let content = server
        .read_kb_file("reference/nix/build-from-drv-path.md")
        .unwrap();
    assert!(content.contains("tags: [\"nix\", \"cli\"]"), "{content}");
    assert!(content.contains("\n## Why it does nothing\n"), "{content}");
    assert!(
        !content.contains("## Notes") && !content.contains("###"),
        "a create body is not a dated note entry: {content}"
    );
    // `created: {{date:YYYY-MM-DD}}` in the template must have resolved.
    assert!(!content.contains("{{"), "{content}");
}

/// An appended note's own headings are pushed below the `### <date>` entry, so
/// they cannot become the section boundary the next append inserts against.
#[tokio::test]
async fn reference_append_note_demotes_its_headings() {
    let server = spawn().await;
    server
        .call(
            "reference_create",
            json!({ "title": "Drv notes", "slug": "nix/drv-notes" }),
        )
        .await;
    server
        .call(
            "reference_append_note",
            json!({ "slug": "nix/drv-notes", "text": "## Forcing a build\n\n```bash\n# not a heading\nnix build\n```\n" }),
        )
        .await;

    let content = server.read_kb_file("reference/nix/drv-notes.md").unwrap();
    assert!(content.contains("#### Forcing a build"), "{content}");
    assert!(content.contains("\n# not a heading\n"), "{content}");
}

// --- tasks_move ---

#[tokio::test]
async fn tasks_move_between_projects() {
    let server = spawn().await;
    server
        .call("projects_create", json!({ "title": "Destination" }))
        .await;

    let create = server
        .call(
            "tasks_create",
            json!({
                "parent": { "kind": "project", "slug": "test-project" },
                "text": "relocate me",
            }),
        )
        .await;
    let id_marker = structured(&create)["id_marker"]
        .as_str()
        .unwrap()
        .to_owned();
    let source = server.read_kb_file("projects/test-project.md").unwrap();
    let sha = git_blob_sha(&source);

    let moved = server
        .call(
            "tasks_move",
            json!({
                "id_marker": id_marker,
                "to": { "kind": "project", "slug": "destination" },
                "expected_sha": sha,
            }),
        )
        .await;
    let s = structured(&moved);
    assert_eq!(s["task"]["file_path"], "projects/destination.md");

    assert!(
        !server
            .read_kb_file("projects/test-project.md")
            .unwrap()
            .contains(&id_marker)
    );
    assert!(
        server
            .read_kb_file("projects/destination.md")
            .unwrap()
            .contains(&id_marker)
    );
}

// --- kb_backlinks / kb_related ---

#[tokio::test]
async fn kb_backlinks_finds_wikilink_references() {
    let server = spawn().await;
    server
        .call(
            "projects_create",
            json!({ "title": "Beta", "goal": "Depends on [[test-project]] to ship." }),
        )
        .await;

    let resp = server
        .call("kb_backlinks", json!({ "target": "test-project" }))
        .await;
    let s = structured(&resp);
    let items = s["items"].as_array().unwrap();
    assert!(items.iter().any(|i| i["path"] == "projects/beta.md"));
}

#[tokio::test]
async fn kb_related_ranks_by_shared_tags() {
    let server = spawn().await;
    // test-project is seeded with tags: [demo].
    server
        .call(
            "projects_create",
            json!({ "title": "Sibling", "tags": ["demo"] }),
        )
        .await;

    let resp = server
        .call(
            "kb_related",
            json!({ "kind": "project", "slug": "test-project" }),
        )
        .await;
    let s = structured(&resp);
    let items = s["items"].as_array().unwrap();
    assert!(items.iter().any(|i| {
        i["path"] == "projects/sibling.md"
            && i["shared_tags"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t == "demo")
    }));
}

// --- kb_git_log ---

#[tokio::test]
async fn kb_git_log_returns_recent_commits() {
    let server = spawn().await;
    server
        .call("inbox_capture", json!({ "body": "a commit to log" }))
        .await;
    let resp = server.call("kb_git_log", json!({ "limit": 5 })).await;
    let s = structured(&resp);
    let commits = s["commits"].as_array().unwrap();
    assert!(!commits.is_empty());
    assert!(commits[0]["sha"].as_str().unwrap().len() >= 40);
    assert!(commits[0]["summary"].as_str().is_some());
}

// --- kb_diff_preview ---

#[tokio::test]
async fn kb_diff_preview_shows_diff_without_committing() {
    let server = spawn().await;
    let original = server.read_kb_file("projects/test-project.md").unwrap();
    let proposed = format!("{original}\nAdded a preview line.\n");
    let resp = server
        .call(
            "kb_diff_preview",
            json!({ "path": "projects/test-project.md", "content": proposed }),
        )
        .await;
    let s = structured(&resp);
    assert!(s["dry_run"].as_bool().unwrap());
    assert!(s["commit_sha"].is_null());
    assert!(
        s["diff"]
            .as_str()
            .unwrap()
            .contains("Added a preview line.")
    );
    // Unchanged on disk.
    assert_eq!(
        server.read_kb_file("projects/test-project.md").unwrap(),
        original
    );
}

// --- archive_move / archive_restore (admin) ---

#[tokio::test]
async fn archive_move_then_restore_roundtrip() {
    let server = spawn().await;
    server
        .call("projects_create", json!({ "title": "Throwaway" }))
        .await;
    assert!(server.read_kb_file("projects/throwaway.md").is_some());

    // confirm required.
    let no_confirm = server
        .call("archive_move", json!({ "path": "projects/throwaway.md" }))
        .await;
    assert_eq!(no_confirm["error"]["code"], -32005);

    let moved = server
        .call(
            "archive_move",
            json!({ "path": "projects/throwaway.md", "confirm": true }),
        )
        .await;
    let s = structured(&moved);
    assert_eq!(
        s["entity"]["archived_path"],
        "archive/projects/throwaway.md"
    );
    assert!(server.read_kb_file("projects/throwaway.md").is_none());
    assert!(
        server
            .read_kb_file("archive/projects/throwaway.md")
            .is_some()
    );

    let restored = server
        .call(
            "archive_restore",
            json!({ "path": "projects/throwaway.md" }),
        )
        .await;
    let s = structured(&restored);
    assert_eq!(s["entity"]["restored_path"], "projects/throwaway.md");
    assert!(server.read_kb_file("projects/throwaway.md").is_some());
    assert!(
        server
            .read_kb_file("archive/projects/throwaway.md")
            .is_none()
    );
}

fn git_blob_sha(content: &str) -> String {
    use sha1::{Digest, Sha1};
    let header = format!("blob {}\0", content.len());
    let mut hasher = Sha1::new();
    hasher.update(header.as_bytes());
    hasher.update(content.as_bytes());
    hex::encode(hasher.finalize())
}
