//! Snapshot tests for the v1 mutating MCP tools (sub-plan 07).

use std::sync::{Arc, Mutex};

use reqwest::Client;
use serde_json::{Value, json};
use sklad_auth::{Scope, Scopes, ShareStore, TokenStore};
use sklad_server::auth_layer::AuthLayer;
use sklad_storage::fs::Root;
use sklad_storage::git::Repo;
use sklad_storage::kb::Kb;
use sklad_storage::write::WritePipeline;
use sklad_tools::write::WriteCtx;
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
/// test can swap a template (templates load with the definition at boot).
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
    let index = Arc::new(Kb::load(root.path()).unwrap());

    let raw_repo = Repo::open_or_init(root.path()).unwrap();
    {
        let sig = git2::Signature::now("test", "test@example.com").unwrap();
        raw_repo
            .commit_change(std::path::Path::new(".kb/framework.toml"), "init", &sig)
            .unwrap();
    }
    let pipeline = WritePipeline::new(
        (*root).clone(),
        Arc::new(Mutex::new(raw_repo)),
        Arc::clone(&index),
        "sklad".to_owned(),
        "noreply@example.com".to_owned(),
    );
    let write_ctx = WriteCtx::new(
        pipeline,
        Arc::clone(&index),
        Arc::clone(&root),
        "UTC".to_owned(),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let ct = tokio_util::sync::CancellationToken::new();
    let server_version = sklad_tools::version().to_owned();
    let r2 = Arc::clone(&root);
    let i2 = Arc::clone(&index);
    let wc = write_ctx.clone();
    let share_ctx = sklad_tools::share::ShareCtx {
        store: shares.clone(),
        public_base_url: "https://kb.example.test".to_owned(),
    };
    let mcp_service = rmcp::transport::streamable_http_server::StreamableHttpService::new(
        move || {
            Ok(sklad_tools::SkladHandler::new_with_write(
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
    let router = sklad_server::router::build(
        auth.layer(mcp_service),
        sklad_server::router::RouterParts::default(),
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

const DEFINITION: &str = include_str!("fixtures/know-mini/.kb/framework.toml");

fn seed_kb(kb_dir: &std::path::Path) {
    for sub in [
        "inbox",
        "projects",
        "people",
        "journal/2026/05",
        ".kb/templates",
    ] {
        std::fs::create_dir_all(kb_dir.join(sub)).unwrap();
    }
    std::fs::write(kb_dir.join(".kb/framework.toml"), DEFINITION).unwrap();
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/know-mini/.kb/templates");
    for t in std::fs::read_dir(fixture).unwrap() {
        let t = t.unwrap().path();
        std::fs::copy(
            &t,
            kb_dir.join(".kb/templates").join(t.file_name().unwrap()),
        )
        .unwrap();
    }
    std::fs::write(
        kb_dir.join(".kb/templates/daily.md"),
        "---\ntags: [journal]\n---\n\n# {{date}}\n\n## Tasks\n\n## Notes\n",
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
    // The kind's template, the caller's tags, then the body.
    assert!(content.starts_with("---\ncaptured: "), "{content}");
    assert!(content.contains("quick"), "{content}");
    assert!(
        content.trim_end().ends_with("# Hello\n\nfirst note"),
        "{content}"
    );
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

#[tokio::test]
async fn journal_append_creates_missing_day() {
    let server = spawn().await;
    // The day's month directory doesn't exist either.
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

// --- kb_create ---

fn errors(s: &Value) -> Vec<Value> {
    s["violations"]
        .as_array()
        .map(|v| {
            v.iter()
                .filter(|v| v["severity"] == "error")
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

/// A whole note in one call: the template, the caller's fields, and a body.
#[tokio::test]
async fn kb_create_writes_template_fields_and_body_in_one_commit() {
    let server = spawn().await;
    let s = structured(
        &server
            .call(
                "kb_create",
                json!({
                    "kind": "project",
                    "title": "Beta",
                    "set": { "tags": ["demo"] },
                    "body": "Depends on [the fixture](/projects/test-project.md).",
                }),
            )
            .await,
    );
    assert_eq!(s["path"], "projects/beta.md", "{s}");
    assert!(s["commit_sha"].as_str().unwrap().len() >= 40);
    assert!(errors(&s).is_empty(), "{s}");
    let content = server.read_kb_file("projects/beta.md").unwrap();
    assert!(
        content.contains("tags:\n- demo") || content.contains("tags: [demo]"),
        "{content}"
    );
    assert!(content.contains("status: active"), "{content}");
    assert!(
        content
            .trim_end()
            .ends_with("Depends on [the fixture](/projects/test-project.md).")
    );

    // The link and the shared tag are visible to the read tools at once.
    let s = structured(
        &server
            .call("kb_backlinks", json!({ "target": "test-project" }))
            .await,
    );
    assert!(
        s["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["path"] == "projects/beta.md"),
        "{s}"
    );
    let s = structured(
        &server
            .call("kb_related", json!({ "path": "projects/test-project.md" }))
            .await,
    );
    assert!(
        s["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["path"] == "projects/beta.md"
                && i["reasons"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|t| t == "shared:tags=demo")),
        "{s}"
    );
}

/// Paths come from the definition: `{path}` prefixes, directory units, and
/// standalone templates at a caller's path.
#[tokio::test]
async fn kb_create_places_units_by_the_definition() {
    let server = spawn().await;
    let path = |resp: Value| structured(&resp)["path"].as_str().map(str::to_owned);
    let reference = server
        .call(
            "kb_create",
            json!({ "kind": "reference", "title": "Systemd timers", "bind": { "path": "linux" } }),
        )
        .await;
    assert_eq!(
        path(reference).as_deref(),
        Some("reference/linux/systemd-timers.md")
    );

    let ticket = server
        .call(
            "kb_create",
            json!({ "kind": "ticket", "title": "Backup rotation", "bind": { "handle": "know-7" } }),
        )
        .await;
    assert_eq!(
        path(ticket).as_deref(),
        Some("tickets/know-7_backup-rotation/TICKET.md")
    );
    assert!(
        server
            .read_kb_file("tickets/know-7_backup-rotation/TICKET.md")
            .unwrap()
            .contains("state: intake")
    );

    let session = server
        .call(
            "kb_create",
            json!({ "kind": "session", "title": "Kickoff", "path": "projects/test-project/kickoff.md", "dry_run": true }),
        )
        .await;
    let s = structured(&session);
    assert_eq!(s["path"], "projects/test-project/kickoff.md", "{s}");
    assert!(s["commit_sha"].is_null());
}

#[tokio::test]
async fn kb_create_refuses_what_the_definition_refuses() {
    let server = spawn().await;
    for args in [
        json!({ "kind": "nope", "title": "X" }),
        json!({ "kind": "project", "title": "Test Project" }),
        json!({ "kind": "project", "title": "X", "set": { "status": "bogus" } }),
        json!({ "kind": "reference", "title": "X", "bind": { "path": "../out" } }),
        json!({ "kind": "project", "title": "  " }),
    ] {
        let resp = server.call("kb_create", args.clone()).await;
        assert_eq!(resp["error"]["code"], -32602, "{args}: {resp}");
    }
}

/// Error-level findings refuse the create, as `sklad new` does; the rest are
/// reported.
#[tokio::test]
async fn kb_create_refuses_errors_and_reports_the_rest() {
    let server = spawn().await;
    let resp = server
        .call(
            "kb_create",
            json!({ "kind": "area", "title": "Garden", "body": "See [plan](/areas/missing.md)." }),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32602, "{resp}");
    assert!(
        resp["error"]["message"]
            .as_str()
            .unwrap()
            .contains("link.broken"),
        "{resp}"
    );
    assert!(server.read_kb_file("areas/garden.md").is_none());

    let s = structured(
        &server
            .call(
                "kb_create",
                json!({ "kind": "area", "title": "Garden", "body": "See [[test-project]]." }),
            )
            .await,
    );
    assert!(s["commit_sha"].as_str().is_some(), "{s}");
    let rules: Vec<&Value> = s["violations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| &v["rule"])
        .collect();
    assert_eq!(rules, [&json!("link.noncanonical")], "{s}");
}

/// Only markdown is written: the policy scan and `sklad check` cover it.
#[tokio::test]
async fn kb_edit_and_kb_create_write_markdown_only() {
    let server = spawn_with(|dir| std::fs::write(dir.join("notes.txt"), "plain\n").unwrap()).await;
    let resp = server
        .call(
            "kb_edit",
            json!({ "path": "notes.txt", "edits": [{ "old_str": "plain", "new_str": "AKIAABCDEFGHIJKLMNOP" }] }),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32602, "{resp}");
    assert_eq!(server.read_kb_file("notes.txt").unwrap(), "plain\n");

    let resp = server
        .call(
            "kb_create",
            json!({ "kind": "session", "title": "Data", "path": "projects/test-project/data.txt" }),
        )
        .await;
    assert!(resp.get("error").is_some(), "{resp}");
    assert!(
        server
            .read_kb_file("projects/test-project/data.txt")
            .is_none()
    );

    // The pipeline scans markdown outside `[policy] include` as well.
    let resp = server
        .call(
            "kb_edit",
            json!({ "path": "projects/test-project.md", "edits": [{ "old_str": "A fixture.", "new_str": "ghp_abcdefghijklmnopqrstuvwxyz" }] }),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32003, "{resp}");
}

/// A symlink to a directory outside the vault never gets a directory made
/// through it.
#[cfg(unix)]
#[tokio::test]
async fn kb_create_makes_no_directory_through_a_symlink() {
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().to_path_buf();
    let server = spawn_with(move |dir| {
        std::fs::create_dir_all(dir.join("reference")).unwrap();
        std::os::unix::fs::symlink(&target, dir.join("reference/escape")).unwrap();
    })
    .await;
    let resp = server
        .call(
            "kb_create",
            json!({ "kind": "reference", "title": "Out", "bind": { "path": "escape/sub" } }),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32001, "{resp}");
    assert!(!outside.path().join("sub").exists());
}

/// Output is capped: long lines are cut, and the total stops near the cap.
#[tokio::test]
async fn kb_grep_and_kb_read_cap_their_output() {
    let line = format!("needle {}\n", "x".repeat(2000));
    let big = format!("# Big\n\n{}", line.repeat(400));
    let server =
        spawn_with(move |dir| std::fs::write(dir.join("projects/big.md"), big).unwrap()).await;

    let s = structured(
        &server
            .call(
                "kb_grep",
                json!({ "pattern": "needle", "max_matches": 500 }),
            )
            .await,
    );
    let matches = s["matches"].as_array().unwrap();
    assert_eq!(s["truncated"], true, "{}", matches.len());
    assert!(matches.len() < 400);
    let text = matches[0]["text"].as_str().unwrap();
    assert!(
        text.ends_with('…') && text.chars().count() == 501,
        "{}",
        text.len()
    );

    // Read in pieces until done; the pieces add up to the file.
    let mut whole = String::new();
    let mut from = 1;
    loop {
        let part = structured(
            &server
                .call(
                    "kb_read",
                    json!({ "path": "projects/big.md", "from_line": from }),
                )
                .await,
        );
        let content = part["content"].as_str().unwrap();
        assert!(
            content.len() <= 256 * 1024 && part["lines"][0] == from,
            "{part}"
        );
        whole.push_str(content);
        match part["next_line"].as_u64() {
            Some(next) => {
                assert_eq!(part["lines"][1].as_u64().unwrap() + 1, next);
                from = next;
            }
            None => break,
        }
    }
    assert!(from > 1, "the file should not fit one read");
    assert_eq!(whole, server.read_kb_file("projects/big.md").unwrap());
}

// --- kb_edit ---

#[tokio::test]
async fn kb_edit_applies_ordered_edits_as_one_commit() {
    let server = spawn().await;
    let path = "projects/test-project.md";
    let read = structured(&server.call("kb_read", json!({ "path": path })).await);
    let sha = read["blob_sha"].as_str().unwrap().to_owned();

    let s = structured(
        &server
            .call(
                "kb_edit",
                json!({
                    "path": path,
                    "expected_sha": sha,
                    "edits": [
                        { "old_str": "## Tasks\n", "new_str": "## Tasks\n\n- [ ] Ship it @due(2026-06-01)\n" },
                        { "old_str": "status: active", "new_str": "status: paused" },
                    ],
                }),
            )
            .await,
    );
    assert!(s["commit_sha"].as_str().unwrap().len() >= 40, "{s}");
    assert!(s["diff"].as_str().unwrap().contains("+- [ ] Ship it"));
    assert!(errors(&s).is_empty(), "{s}");
    let content = server.read_kb_file(path).unwrap();
    assert!(content.contains("status: paused") && content.contains("- [ ] Ship it"));

    // The old sha is stale now.
    let resp = server
        .call(
            "kb_edit",
            json!({ "path": path, "expected_sha": sha, "edits": [{ "old_str": "Ship it", "new_str": "x" }] }),
        )
        .await;
    assert_eq!(resp["error"]["code"], -32002, "{resp}");

    // The edit sees the new task at once.
    let next = structured(
        &server
            .call("kb_next", json!({ "today": "2026-05-30" }))
            .await,
    );
    assert!(
        next["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["text"] == "Ship it"),
        "{next}"
    );
}

#[tokio::test]
async fn kb_edit_dry_run_and_refusals() {
    let server = spawn().await;
    let path = "projects/test-project.md";
    let before = server.read_kb_file(path).unwrap();

    let s = structured(
        &server
            .call(
                "kb_edit",
                json!({ "path": path, "dry_run": true, "edits": [{ "old_str": "A fixture.", "new_str": "A preview." }] }),
            )
            .await,
    );
    assert!(s["commit_sha"].is_null() && s["dry_run"] == true, "{s}");
    assert!(s["diff"].as_str().unwrap().contains("+A preview."));
    assert_eq!(server.read_kb_file(path).unwrap(), before);

    let edit = |path: &str, old: &str, new: &str| json!({ "path": path, "edits": [{ "old_str": old, "new_str": new }] });
    for (args, code) in [
        (edit(path, "## ", "x"), -32004),
        (edit(path, "not there", "x"), -32004),
        (edit(path, "", "x"), -32602),
        (edit(".kb/templates/project.md", "status", "x"), -32001),
        (edit("projects/missing.md", "a", "b"), -32001),
        (edit(path, "A fixture.", "Mail someone@example.org"), -32003),
    ] {
        let resp = server.call("kb_edit", args.clone()).await;
        assert_eq!(resp["error"]["code"], code, "{args}: {resp}");
    }
    assert_eq!(server.read_kb_file(path).unwrap(), before);
}

/// An edit that breaks a rule still commits and says what broke.
#[tokio::test]
async fn kb_edit_reports_check_violations() {
    let server = spawn().await;
    let s = structured(
        &server
            .call(
                "kb_edit",
                json!({
                    "path": "projects/test-project.md",
                    "edits": [{ "old_str": "status: active\n", "new_str": "" }],
                }),
            )
            .await,
    );
    assert!(s["commit_sha"].as_str().is_some(), "{s}");
    let errors = errors(&s);
    assert!(errors.iter().any(|v| v["rule"] == "fm.required"), "{s}");
}

// --- archive_move / archive_restore (admin) ---

#[tokio::test]
async fn archive_move_then_restore_roundtrip() {
    let server = spawn().await;
    server
        .call(
            "kb_create",
            json!({ "kind": "project", "title": "Throwaway" }),
        )
        .await;
    assert!(server.read_kb_file("projects/throwaway.md").is_some());

    let no_confirm = server
        .call("archive_move", json!({ "path": "projects/throwaway.md" }))
        .await;
    assert_eq!(no_confirm["error"]["code"], -32005);

    let moved = structured(
        &server
            .call(
                "archive_move",
                json!({ "path": "projects/throwaway.md", "confirm": true }),
            )
            .await,
    );
    assert_eq!(
        moved["entity"]["archived_path"],
        "archive/projects/throwaway.md"
    );
    assert!(server.read_kb_file("projects/throwaway.md").is_none());
    assert!(
        server
            .read_kb_file("archive/projects/throwaway.md")
            .is_some()
    );

    let restored = structured(
        &server
            .call(
                "archive_restore",
                json!({ "path": "projects/throwaway.md" }),
            )
            .await,
    );
    assert_eq!(restored["entity"]["restored_path"], "projects/throwaway.md");
    assert!(server.read_kb_file("projects/throwaway.md").is_some());
    assert!(
        server
            .read_kb_file("archive/projects/throwaway.md")
            .is_none()
    );
}

// --- excluded paths ---

const SECRET: &str = "tickets/know-1_private/artifacts/secret.md";

/// A ticket whose `artifacts/` the definition excludes, with a committed
/// file in it, and an archived copy of another one.
fn seed_private(kb_dir: &std::path::Path) {
    std::fs::create_dir_all(kb_dir.join("tickets/know-1_private/artifacts")).unwrap();
    std::fs::write(
        kb_dir.join("tickets/know-1_private/TICKET.md"),
        "---\nstate: intake\ntags: []\n---\n\n# Private\n\n## Goal\n\nG.\n\n## Acceptance criteria\n\n- A.\n",
    )
    .unwrap();
    std::fs::write(kb_dir.join(SECRET), "# Secret\n\nzanzibar private\n").unwrap();
    std::fs::create_dir_all(kb_dir.join("private")).unwrap();
    std::fs::write(kb_dir.join("private/note.md"), "# Note\n\nzanzibar vault\n").unwrap();
    let archived = kb_dir.join("archive/tickets/know-1_private/artifacts");
    std::fs::create_dir_all(&archived).unwrap();
    std::fs::write(archived.join("old.md"), "# Old\n\nzanzibar old\n").unwrap();
}

/// Every tool that takes a path answers for an excluded file exactly as for
/// a missing one, and no write lands in an excluded directory.
#[tokio::test]
async fn excluded_paths_read_as_missing_for_every_path_tool() {
    let server = spawn_with(seed_private).await;
    let missing = "tickets/know-1_private/artifacts/nothing.md";
    {
        let repo = sklad_storage::git::Repo::open(&server.kb_dir).unwrap();
        let sig = git2::Signature::now("test", "test@example.com").unwrap();
        repo.commit_change(std::path::Path::new(SECRET), "secret", &sig)
            .unwrap();
    }
    let calls = |path: &str| {
        let edit = json!([{ "old_str": "zanzibar", "new_str": "x" }]);
        vec![
            ("kb_read", json!({ "path": path })),
            ("kb_read", json!({ "path": path, "section": "#secret" })),
            ("kb_edit", json!({ "path": path, "edits": edit })),
            ("kb_git_log", json!({ "path": path })),
            ("kb_related", json!({ "path": path })),
            ("share_create", json!({ "path": path })),
            ("archive_move", json!({ "path": path, "confirm": true })),
            (
                "archive_restore",
                json!({ "path": path.replace("secret", "old") }),
            ),
        ]
    };
    // Code, message and data match once the path itself is masked.
    let masked = |resp: &Value, path: &str| {
        let old = path.replace("secret", "old");
        resp["error"]
            .to_string()
            .replace(&old, "<path>")
            .replace(path, "<path>")
    };
    let variant = "Tickets/know-1_private/Artifacts/secret.md";
    // A member `ignore` match, its case variant, and `[vault] exclude`.
    for path in [SECRET, variant, "private/note.md"] {
        for ((tool, excluded), (_, absent)) in calls(path).into_iter().zip(calls(missing)) {
            let a = server.call(tool, excluded.clone()).await;
            let b = server.call(tool, absent).await;
            assert!(a.get("error").is_some(), "{tool} {excluded}: {a}");
            assert_eq!(masked(&a, path), masked(&b, missing), "{tool}");
        }
    }
    let log = structured(&server.call("kb_git_log", json!({})).await);
    assert!(
        log["commits"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["summary"] != "secret"),
        "{log}"
    );

    let s = structured(
        &server
            .call("kb_backlinks", json!({ "target": SECRET }))
            .await,
    );
    assert!(s["target"].is_null(), "{s}");
    let s = structured(
        &server
            .call("kb_grep", json!({ "pattern": "zanzibar" }))
            .await,
    );
    assert_eq!(s["matches"], json!([]), "{s}");
    let s = structured(
        &server
            .call(
                "kb_search",
                json!({ "query": "zanzibar", "include_archived": true }),
            )
            .await,
    );
    assert_eq!(s["items"], json!([]), "{s}");

    // No write into the excluded directory, whatever the tool.
    let resp = server
        .call(
            "kb_create",
            json!({ "kind": "session", "title": "Leak", "path": "tickets/know-1_private/artifacts/leak.md" }),
        )
        .await;
    assert!(resp.get("error").is_some(), "{resp}");
    assert!(
        server
            .read_kb_file("tickets/know-1_private/artifacts/leak.md")
            .is_none()
    );
    let resp = server
        .call(
            "kb_create",
            json!({ "kind": "session", "title": "Leak", "path": "private/leak.md" }),
        )
        .await;
    assert!(resp.get("error").is_some(), "{resp}");
    assert!(server.read_kb_file("private/leak.md").is_none());
    assert_eq!(
        server.read_kb_file(SECRET).unwrap(),
        "# Secret\n\nzanzibar private\n"
    );
}
