//! HTTP-level tests for the read-only web surface.
//!
//! These boot a real server on an ephemeral port against the fixture KB using
//! the same `router::build` the binary calls, then drive it with an HTTP
//! client — so what is asserted is what a browser would actually receive.

use std::sync::Arc;

use kbmcp_auth::{ShareStore, TokenStore};
use kbmcp_server::auth_layer::AuthLayer;
use kbmcp_server::router::RouterParts;
use kbmcp_server::web::WebState;
use kbmcp_storage::fs::Root;
use kbmcp_storage::index::Index;
use reqwest::{Client, Response, StatusCode};
use tower::Layer;

struct TestServer {
    base: String,
    shares: ShareStore,
    client: Client,
    _dir: tempfile::TempDir,
}

fn fixture_path() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("storage")
        .join("tests")
        .join("fixtures")
        .join("know-mini")
}

/// Copy `from` into `to`, stamping every file with one fixed mtime: the home
/// page orders notes by modification time, and a git checkout leaves the
/// fixture's files with whatever times the clone happened to take.
fn copy_with_fixed_mtimes(from: &std::path::Path, to: &std::path::Path) {
    let stamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_780_000_000);
    std::fs::create_dir_all(to).unwrap();
    for item in std::fs::read_dir(from).unwrap() {
        let item = item.unwrap();
        let target = to.join(item.file_name());
        if item.file_type().unwrap().is_dir() {
            copy_with_fixed_mtimes(&item.path(), &target);
        } else {
            std::fs::copy(item.path(), &target).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&target)
                .unwrap()
                .set_modified(stamp)
                .unwrap();
        }
    }
}

async fn spawn() -> TestServer {
    let dir = tempfile::tempdir().unwrap();
    let auth_db = dir.path().join("auth.sqlite");
    let kb = dir.path().join("kb");
    copy_with_fixed_mtimes(&fixture_path(), &kb);

    let token_store = TokenStore::open(&auth_db).await.unwrap();
    token_store.migrate().await.unwrap();
    let shares = ShareStore::open(&auth_db).await.unwrap();
    shares.migrate().await.unwrap();

    let root = Arc::new(Root::new(kb).unwrap());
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

    let auth = AuthLayer::new(token_store);
    let router = kbmcp_server::router::build(
        auth.layer(mcp_service),
        RouterParts {
            web: Some(WebState {
                index: Arc::clone(&index),
                root: Arc::clone(&root),
                shares: shares.clone(),
                timezone: "UTC".to_owned(),
            }),
            ..Default::default()
        },
    );

    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    TestServer {
        base: format!("http://{addr}"),
        shares,
        client: Client::new(),
        _dir: dir,
    }
}

impl TestServer {
    async fn get(&self, path: &str) -> Response {
        self.client
            .get(format!("{}{path}", self.base))
            .send()
            .await
            .unwrap()
    }
}

/// Strip the volatile parts of a rendered page so a snapshot asserts
/// structure, not the ephemeral port the test happened to bind, the day it
/// ran (every relative date sits in a `<time>`), or the stylesheet's hash.
fn mask(html: &str, base: &str) -> String {
    let time = regex::Regex::new(r#"<time([^>]*?) datetime="[^"]*">[^<]*</time>"#).unwrap();
    // Stale-group ages are counted from the real today, so they grow daily.
    let age = regex::Regex::new(r#"<span class="age">[^<]*</span>"#).unwrap();
    let version = regex::Regex::new(r"kb\.css\?v=[0-9a-f]+").unwrap();
    let html = html.replace(base, "http://[server]");
    let html = time.replace_all(&html, "<time$1>[time]</time>");
    let html = age.replace_all(&html, r#"<span class="age">[age]</span>"#);
    version.replace_all(&html, "kb.css?v=[hash]").into_owned()
}

// --- owner tier -----------------------------------------------------------

#[tokio::test]
async fn home_shows_active_projects_due_tasks_and_the_vault_tree() {
    let server = spawn().await;
    let resp = server.get("/").await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["x-robots-tag"], "noindex, nofollow");

    let body = resp.text().await.unwrap();
    assert!(
        body.contains(r#"<form class="search" action="/search""#),
        "{body}"
    );
    // Titles come from each note's first heading.
    assert!(
        body.contains(
            r#"<a href="/projects/test-project"><span class="trunc"><span class="title">Test Project</span>"#
        ),
        "{body}"
    );
    // Fixture due dates are all in the past, and long enough ago to be stale.
    assert!(
        body.contains(r#"<h2 class="eyebrow" id="h-overdue">Overdue"#),
        "{body}"
    );
    assert!(body.contains("Review PR #42"), "{body}");
    assert!(body.contains("Overdue: Implement the parser"), "{body}");
    assert!(
        body.contains(r#"<span class="open">2 open</span>"#),
        "{body}"
    );
    assert!(body.contains(r#"<nav class="sidebar" id="nav""#), "{body}");
    assert!(
        body.contains(r#"href="/reference/books/rust-book""#),
        "{body}"
    );
    assert!(!body.contains("/templates/"), "templates leaked: {body}");
}

#[tokio::test]
async fn sidebar_marks_and_opens_the_current_page() {
    let server = spawn().await;
    let body = server
        .get("/reference/books/rust-book")
        .await
        .text()
        .await
        .unwrap();
    assert!(
        body.contains(r#"href="/reference/books/rust-book" title="The Rust Programming Language" aria-current="page""#),
        "{body}"
    );
    assert!(
        body.contains(r#"<details class="section" open><summary><span>Reference</span>"#),
        "{body}"
    );
    assert!(
        body.contains(r#"<nav class="crumbs" aria-label="Breadcrumb"><a href="/">Home</a>"#),
        "{body}"
    );
}

#[tokio::test]
async fn search_lists_matching_notes_with_escaped_snippets() {
    let server = spawn().await;
    let resp = server.get("/search?q=rust").await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.text().await.unwrap();
    assert!(
        body.contains(r#"href="/reference/books/rust-book""#),
        "{body}"
    );
    assert!(body.contains("<mark>"), "{body}");
    assert!(body.contains(r#"value="rust""#), "{body}");

    let empty = server.get("/search").await.text().await.unwrap();
    assert!(!empty.contains("No matches."), "{empty}");
}

#[tokio::test]
async fn extensionless_path_renders_the_note() {
    let server = spawn().await;
    let resp = server.get("/reference/books/rust-book").await;
    assert_eq!(resp.status(), StatusCode::OK);

    let body = resp.text().await.unwrap();
    assert!(body.contains("The Rust Programming Language"), "{body}");
    // Frontmatter is summarized, never emitted raw.
    assert!(!body.contains("tags: [rust"), "{body}");
    assert!(body.contains("programming"), "raw tag values shown: {body}");
}

#[tokio::test]
async fn owner_page_renders_wikilinks_tasks_tables_and_hides_dataview() {
    let server = spawn().await;
    let body = server
        .get("/reference/rendering-showcase")
        .await
        .text()
        .await
        .unwrap();

    assert!(
        body.contains(r#"href="/people/jane-doe">jane-doe<"#),
        "{body}"
    );
    assert!(
        body.contains(r#"href="/people/jane-doe">Jane by full path<"#),
        "{body}"
    );
    assert!(body.contains(r#"type="checkbox""#), "{body}");
    assert!(body.contains("<table>"), "{body}");
    assert!(!body.contains("LIST FROM"), "dataview leaked: {body}");
    assert!(body.contains("fenced code survives"), "{body}");
    // An `![[embed]]` is a link to its target, never an <img> pointing at a
    // page, and a hand-written Markdown link is left alone.
    assert!(!body.contains("<img"), "embed rendered as an image: {body}");
    assert!(
        body.contains(r#"href="/people/jane-doe">Jane, plain Markdown<"#),
        "{body}"
    );
}

#[tokio::test]
async fn the_page_fallback_answers_only_get() {
    let server = spawn().await;
    let resp = server
        .client
        .post(format!("{}/reference/books/rust-book", server.base))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn directory_without_index_md_is_not_a_page() {
    // The fixture has no directory-form entity, so this asserts the other half
    // of the resolution rule: `<dir>` must not resolve when `<dir>/index.md`
    // is absent.
    let server = spawn().await;
    assert_eq!(
        server.get("/reference/books").await.status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn traversal_and_non_markdown_paths_are_rejected() {
    let server = spawn().await;
    for path in [
        "/../../../../etc/passwd",
        "/%2e%2e%2f%2e%2e%2fetc%2fpasswd",
        "/does/not/exist",
        // A directory with no `index.md` is not a page.
        "/reference",
    ] {
        let resp = server.get(path).await;
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "{path} should not be served"
        );
    }
}

/// The `.md` suffix is accepted as well as stripped, so a path copied out of
/// `kb_get` or a shell resolves to the same page as the extension-less form.
#[tokio::test]
async fn explicit_md_suffix_resolves_to_the_same_page() {
    let server = spawn().await;
    assert_eq!(
        server.get("/reference/books/rust-book.md").await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn reserved_prefixes_are_not_shadowed_by_the_web_fallback() {
    let server = spawn().await;
    assert_eq!(server.get("/healthz").await.status(), StatusCode::OK);
    // `/mcp` is behind the auth layer; the point is that it is not a 404 from
    // the web fallback.
    assert_eq!(
        server.get("/mcp").await.status(),
        StatusCode::UNAUTHORIZED,
        "the web fallback must not shadow /mcp"
    );
}

#[tokio::test]
async fn note_page_draws_its_own_title_and_an_outline() {
    let server = spawn().await;
    let body = server
        .get("/reference/rendering-showcase")
        .await
        .text()
        .await
        .unwrap();
    assert_eq!(body.matches("<h1>").count(), 1, "{body}");
    assert!(
        body.contains(r#"<aside class="toc" aria-label="On this page">"#),
        "{body}"
    );
    assert!(
        body.contains(r##"<a href="#checklist">Checklist</a>"##),
        "{body}"
    );
    assert!(body.contains(r#"<h2 id="checklist">"#), "{body}");
}

// --- assets ---------------------------------------------------------------

#[tokio::test]
async fn assets_are_served_with_long_lived_caching() {
    let server = spawn().await;
    let body = server.get("/").await.text().await.unwrap();
    let href = body
        .split(r#"<link rel="stylesheet" href=""#)
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("page links its stylesheet")
        .to_owned();
    assert!(href.starts_with("/s/assets/kb.css?v="), "{href}");

    let css = server.get(&href).await;
    assert_eq!(css.status(), StatusCode::OK);
    assert_eq!(css.headers()["content-type"], "text/css; charset=utf-8");
    assert_eq!(
        css.headers()["cache-control"],
        "public, max-age=31536000, immutable"
    );
    let css = css.text().await.unwrap();
    assert!(css.contains("@font-face"), "{css}");
    assert!(css.contains(".hl-"), "highlighting colours missing");

    let font = server.get("/s/assets/geist-latin-wght-normal.woff2").await;
    assert_eq!(font.status(), StatusCode::OK);
    assert_eq!(font.headers()["content-type"], "font/woff2");
    assert!(font.bytes().await.unwrap().starts_with(b"wOF2"));

    for missing in ["/s/assets/nope.woff2", "/s/assets/..%2fauth.sqlite"] {
        assert_eq!(
            server.get(missing).await.status(),
            StatusCode::NOT_FOUND,
            "{missing}"
        );
    }
}

// --- share tier -----------------------------------------------------------

#[tokio::test]
async fn shared_page_omits_metadata_and_flattens_wikilinks() {
    let server = spawn().await;
    let link = server
        .shares
        .issue("reference/rendering-showcase.md", Some("for jane"))
        .await
        .unwrap();

    let resp = server.get(&format!("/s/{}", link.id)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["x-robots-tag"], "noindex, nofollow");
    assert_eq!(resp.headers()["cache-control"], "no-store");

    let body = resp.text().await.unwrap();
    assert!(body.contains("Rendering Showcase"), "{body}");
    assert!(
        body.contains(r#"<meta name="robots" content="noindex, nofollow">"#),
        "{body}"
    );
    // No navigation out of the shared page, and no vault metadata. That covers
    // wikilinks, embeds, and hand-written Markdown links into the KB alike.
    assert!(!body.contains("/people/jane-doe"), "{body}");
    assert!(!body.contains("<img"), "{body}");
    assert!(
        body.contains("jane-doe") && body.contains("Jane, plain Markdown"),
        "link text should survive: {body}"
    );
    // Links to other sites are somebody else's page and stay clickable.
    assert!(body.contains(r#"href="https://commonmark.org/""#), "{body}");
    assert!(!body.contains("reference/rendering-showcase"), "{body}");
    assert!(!body.contains("filing-system"), "tags leaked: {body}");
    assert!(
        body.contains("Shared from a private knowledge base."),
        "{body}"
    );
    // Flattened links stay visibly marked as references.
    assert!(
        body.contains(r#"<span class="xref" title="Not included in this share">jane-doe</span>"#),
        "{body}"
    );
    // The vault tree is a map of every note; it must never reach a recipient.
    assert!(!body.contains("<nav"), "{body}");
    assert!(!body.contains(r#"action="/search""#), "{body}");
}

#[tokio::test]
async fn every_share_failure_returns_a_byte_identical_404() {
    let server = spawn().await;

    let revoked = server.shares.issue("areas/health.md", None).await.unwrap();
    server.shares.revoke(&revoked.id).await.unwrap();
    let dangling = server
        .shares
        .issue("reference/deleted-since.md", None)
        .await
        .unwrap();

    let cases = [
        format!("/s/{}", revoked.id),           // revoked
        "/s/aaaaaaaaaaaaaaaaaaaaaa".to_owned(), // unknown, well-formed
        "/s/nope".to_owned(),                   // malformed
        format!("/s/{}", dangling.id),          // page no longer on disk
    ];

    let mut seen: Vec<(StatusCode, String, String)> = Vec::new();
    for case in &cases {
        let resp = server.get(case).await;
        let status = resp.status();
        let content_type = resp
            .headers()
            .get("content-type")
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_default();
        seen.push((status, content_type, resp.text().await.unwrap()));
    }

    assert_eq!(seen[0].0, StatusCode::NOT_FOUND);
    for other in &seen[1..] {
        assert_eq!(
            *other, seen[0],
            "share failures must be indistinguishable from outside"
        );
    }
}

#[tokio::test]
async fn a_successful_view_records_last_used() {
    let server = spawn().await;
    let link = server.shares.issue("areas/health.md", None).await.unwrap();
    assert!(link.last_used_at.is_none());

    assert_eq!(
        server.get(&format!("/s/{}", link.id)).await.status(),
        StatusCode::OK
    );

    let row = server
        .shares
        .list(true)
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.id == link.id)
        .unwrap();
    assert!(row.last_used_at.is_some(), "view should stamp last_used_at");
}

#[tokio::test]
async fn revoking_one_link_leaves_a_sibling_working() {
    let server = spawn().await;
    let a = server.shares.issue("areas/health.md", None).await.unwrap();
    let b = server.shares.issue("areas/health.md", None).await.unwrap();

    server.shares.revoke(&a.id).await.unwrap();

    assert_eq!(
        server.get(&format!("/s/{}", a.id)).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        server.get(&format!("/s/{}", b.id)).await.status(),
        StatusCode::OK
    );
}

// --- snapshots ------------------------------------------------------------

#[tokio::test]
async fn snapshot_owner_page() {
    let server = spawn().await;
    let body = server
        .get("/reference/rendering-showcase")
        .await
        .text()
        .await
        .unwrap();
    insta::assert_snapshot!("owner_page", mask(&body, &server.base));
}

#[tokio::test]
async fn snapshot_shared_page() {
    let server = spawn().await;
    let link = server
        .shares
        .issue("reference/rendering-showcase.md", None)
        .await
        .unwrap();
    let body = server
        .get(&format!("/s/{}", link.id))
        .await
        .text()
        .await
        .unwrap();
    insta::assert_snapshot!("shared_page", mask(&body, &server.base));
}

#[tokio::test]
async fn snapshot_index_page() {
    let server = spawn().await;
    let body = server.get("/").await.text().await.unwrap();
    insta::assert_snapshot!("index_page", mask(&body, &server.base));
}
