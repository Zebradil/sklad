//! HTTP-level tests for the read-only web surface.
//!
//! These boot a real server on an ephemeral port against the fixture KB using
//! the same `router::build` the binary calls, then drive it with an HTTP
//! client — so what is asserted is what a browser would actually receive.

use std::sync::Arc;

use reqwest::{Client, Response, StatusCode};
use sha2::Digest;
use sklad_auth::{ShareStore, TokenStore};
use sklad_server::auth_layer::AuthLayer;
use sklad_server::router::RouterParts;
use sklad_server::web::WebState;
use sklad_storage::fs::Root;
use sklad_storage::kb::Kb;
use tower::Layer;

struct TestServer {
    base: String,
    shares: ShareStore,
    client: Client,
    _dir: tempfile::TempDir,
}

fn fixture_path() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/know-mini")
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

    let auth = AuthLayer::new(token_store);
    let router = sklad_server::router::build(
        auth.layer(mcp_service),
        RouterParts {
            web: Some(WebState {
                kb: Arc::clone(&index),
                root: Arc::clone(&root),
                shares: shares.clone(),
                public_base_url: "https://kb.example.com".to_owned(),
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
    fn dir(&self) -> std::path::PathBuf {
        self._dir.path().join("kb")
    }

    async fn get(&self, path: &str) -> Response {
        self.client
            .get(format!("{}{path}", self.base))
            .send()
            .await
            .unwrap()
    }

    /// Submit a form the way a browser on one of our own pages does, without
    /// following the redirect that answers it.
    async fn submit(&self, path: &str, fields: &[(&str, &str)]) -> Response {
        self.submit_with(path, fields, &[("sec-fetch-site", "same-origin")])
            .await
    }

    async fn submit_with(
        &self,
        path: &str,
        fields: &[(&str, &str)],
        headers: &[(&str, &str)],
    ) -> Response {
        let body = fields
            .iter()
            .map(|(k, v)| {
                format!(
                    "{k}={}",
                    percent_encoding::utf8_percent_encode(v, percent_encoding::NON_ALPHANUMERIC)
                )
            })
            .collect::<Vec<_>>()
            .join("&");
        let mut req = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
            .post(format!("{}{path}", self.base))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body);
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        req.send().await.unwrap()
    }
}

fn location(resp: &Response) -> String {
    resp.headers()["location"].to_str().unwrap().to_owned()
}

/// Strip the volatile parts of a rendered page so a snapshot asserts
/// structure, not the ephemeral port the test happened to bind, the day it
/// ran (every relative date sits in a `<time>`), or the stylesheet's and the
/// favicon's hashes.
fn mask(html: &str, base: &str) -> String {
    let time = regex::Regex::new(r#"<time([^>]*?) datetime="[^"]*">[^<]*</time>"#).unwrap();
    // Stale-group ages are counted from the real today, so they grow daily.
    let age = regex::Regex::new(r#"<span class="age">[^<]*</span>"#).unwrap();
    let version = regex::Regex::new(r"(kb\.css|favicon\.svg)\?v=[0-9a-f]+").unwrap();
    let html = html.replace(base, "http://[server]");
    let html = time.replace_all(&html, "<time$1>[time]</time>");
    let html = age.replace_all(&html, r#"<span class="age">[age]</span>"#);
    version.replace_all(&html, "$1?v=[hash]").into_owned()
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
    // Section hits name their file and line range.
    assert!(body.contains("reference/books/rust-book.md:"), "{body}");
    assert!(body.contains(r#"value="rust""#), "{body}");

    let empty = server.get("/search").await.text().await.unwrap();
    assert!(!empty.contains("No matches."), "{empty}");
}

#[tokio::test]
async fn search_lists_archived_notes_after_live_ones() {
    let server = spawn().await;
    let body = server.get("/search?q=finished").await.text().await.unwrap();
    // The sidebar links archived notes too; only the results count.
    let main = body
        .split_once("<main")
        .and_then(|(_, rest)| rest.split_once("</main>"))
        .expect(&body)
        .0;
    let (live, archived) = main.split_once("<h2>Archived</h2>").expect(main);
    assert!(
        live.contains(r#"href="/reference/rendering-showcase"#),
        "{main}"
    );
    assert!(!live.contains("retired-effort"), "{main}");
    assert!(
        archived.contains(r#"href="/archive/projects/retired-effort"#),
        "{main}"
    );
    assert!(!archived.contains("rendering-showcase"), "{main}");
    // The page itself still renders.
    let resp = server.get("/archive/projects/retired-effort").await;
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_page_lists_the_notes_linking_to_it() {
    let server = spawn().await;
    let body = server.get("/people/jane-doe").await.text().await.unwrap();
    assert!(body.contains("Linked from"), "{body}");
    assert!(
        body.contains(r#"<a href="/reference/rendering-showcase">Rendering Showcase</a>"#),
        "{body}"
    );
    assert!(body.contains(" · embedded"), "{body}");
}

#[tokio::test]
async fn excluded_files_are_not_served() {
    let server = spawn().await;
    assert!(server.dir().join("private/excluded-note.md").exists());
    for path in ["/private/excluded-note.md", "/private/excluded-note"] {
        assert_eq!(
            server.get(path).await.status(),
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    let record = server
        .shares
        .issue("private/excluded-note.md", None)
        .await
        .unwrap();
    let resp = server.get(&format!("/s/{}", record.id)).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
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
/// `kb_read` or a shell resolves to the same page as the extension-less form.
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

    let href = body
        .split(r#"<link rel="icon" href=""#)
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("page links its favicon")
        .to_owned();
    let version = href
        .strip_prefix("/s/assets/favicon.svg?v=")
        .expect("favicon URL is versioned")
        .to_owned();
    let icon = server.get(&href).await;
    assert_eq!(icon.status(), StatusCode::OK);
    assert_eq!(icon.headers()["content-type"], "image/svg+xml");
    let icon = icon.bytes().await.unwrap();
    let digest = hex::encode(sha2::Sha256::digest(&icon));
    assert!(
        digest.starts_with(&version),
        "{version} is not the hash of the served favicon"
    );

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

// --- minting from the owner tier ------------------------------------------

#[tokio::test]
async fn minting_from_a_note_redirects_back_with_the_link_marked() {
    let server = spawn().await;
    let resp = server
        .submit(
            "/links",
            &[("path", "reference/books/rust-book.md"), ("label", "Jane")],
        )
        .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);

    let links = server.shares.list(true).await.unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].path, "reference/books/rust-book.md");
    assert_eq!(links[0].label.as_deref(), Some("Jane"));
    let id = &links[0].id;
    assert_eq!(
        location(&resp),
        format!("/reference/books/rust-book?link={id}#share")
    );

    let body = server
        .get(&format!("/reference/books/rust-book?link={id}"))
        .await
        .text()
        .await
        .unwrap();
    assert!(
        body.contains(r#"<details class="share" id="share" open>"#),
        "{body}"
    );
    assert!(body.contains(r#"<li aria-current="true">"#), "{body}");
    assert!(
        body.contains(&format!(r#"value="https://kb.example.com/s/{id}""#)),
        "{body}"
    );

    assert_eq!(
        server.get(&format!("/s/{id}")).await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_label_already_used_for_the_page_gives_back_its_link() {
    let server = spawn().await;
    let mint = |label: &'static str| {
        let server = &server;
        async move {
            location(
                &server
                    .submit("/links", &[("path", "areas/health"), ("label", label)])
                    .await,
            )
        }
    };

    let jane = mint("Jane").await;
    assert_eq!(mint(" jane ").await, jane);
    assert_ne!(mint("Bob").await, jane);
    assert_eq!(server.shares.list(true).await.unwrap().len(), 2);

    // A revoked link is never handed back.
    let id = jane
        .split("link=")
        .nth(1)
        .unwrap()
        .trim_end_matches("#share");
    server.shares.revoke(id).await.unwrap();
    assert_ne!(mint("Jane").await, jane);
}

#[tokio::test]
async fn minting_needs_a_real_page_and_a_label() {
    let server = spawn().await;
    for path in ["../etc/passwd", "reference/missing", "reference/books"] {
        let resp = server
            .submit("/links", &[("path", path), ("label", "Jane")])
            .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path}");
    }
    let resp = server
        .submit("/links", &[("path", "areas/health"), ("label", "  ")])
        .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(server.shares.list(false).await.unwrap().is_empty());
}

#[tokio::test]
async fn writes_from_another_site_are_refused() {
    let server = spawn().await;
    let host = server.base.trim_start_matches("http://").to_owned();
    let fields = [("path", "areas/health"), ("label", "Jane")];

    for headers in [
        vec![("sec-fetch-site", "cross-site")],
        vec![("sec-fetch-site", "same-site")],
        vec![("origin", "https://evil.example")],
        vec![],
    ] {
        let resp = server.submit_with("/links", &fields, &headers).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{headers:?}");
    }
    assert!(server.shares.list(false).await.unwrap().is_empty());

    // A browser without fetch metadata still gets through from our origin.
    let origin = server.base.clone();
    let resp = server
        .submit_with("/links", &fields, &[("origin", &origin), ("host", &host)])
        .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);

    let link = &server.shares.list(true).await.unwrap()[0];
    let resp = server
        .submit_with(
            &format!("/links/{}/revoke", link.id),
            &[],
            &[("sec-fetch-site", "cross-site")],
        )
        .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(server.shares.list(true).await.unwrap().len(), 1);
}

#[tokio::test]
async fn revoking_from_the_web_view_returns_where_it_came_from() {
    let server = spawn().await;
    let a = server
        .shares
        .issue("areas/health.md", Some("a"))
        .await
        .unwrap();
    let b = server
        .shares
        .issue("areas/health.md", Some("b"))
        .await
        .unwrap();

    let resp = server
        .submit(&format!("/links/{}/revoke", a.id), &[("back", "page")])
        .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&resp), "/areas/health#share");

    let resp = server
        .submit(&format!("/links/{}/revoke", b.id), &[("back", "list")])
        .await;
    assert_eq!(location(&resp), "/links");

    assert!(server.shares.list(true).await.unwrap().is_empty());
    assert_eq!(
        server.get(&format!("/s/{}", a.id)).await.status(),
        StatusCode::NOT_FOUND
    );

    // Unknown ids are not an error: the link does not work either way.
    let resp = server
        .submit("/links/aaaaaaaaaaaaaaaaaaaaaa/revoke", &[])
        .await;
    assert_eq!(location(&resp), "/links");
}

#[tokio::test]
async fn links_page_lists_live_links_with_their_pages() {
    let server = spawn().await;
    let body = server.get("/links").await.text().await.unwrap();
    assert!(body.contains("Nothing is shared."), "{body}");

    let live = server
        .shares
        .issue("reference/books/rust-book.md", Some("Jane"))
        .await
        .unwrap();
    let gone = server
        .shares
        .issue("areas/health.md", Some("Bob"))
        .await
        .unwrap();
    server.shares.revoke(&gone.id).await.unwrap();

    let resp = server.get("/links").await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.text().await.unwrap();
    assert!(
        body.contains(&format!("https://kb.example.com/s/{}", live.id)),
        "{body}"
    );
    assert!(
        body.contains(r#"<a href="/reference/books/rust-book">The Rust Programming Language</a>"#),
        "{body}"
    );
    assert!(body.contains("never opened"), "{body}");
    assert!(!body.contains(&gone.id), "{body}");
    assert!(body.contains(r#"name="back" value="list""#), "{body}");
}

#[tokio::test]
async fn the_share_panel_lists_only_this_pages_links() {
    let server = spawn().await;
    let here = server
        .shares
        .issue("areas/health.md", Some("Jane"))
        .await
        .unwrap();
    let elsewhere = server
        .shares
        .issue("people/jane-doe.md", Some("Jane"))
        .await
        .unwrap();

    let body = server.get("/areas/health").await.text().await.unwrap();
    assert!(
        body.contains(r#"<details class="share" id="share">"#),
        "{body}"
    );
    assert!(body.contains(&here.id), "{body}");
    assert!(!body.contains(&elsewhere.id), "{body}");
    assert!(
        body.contains(r#"<input type="hidden" name="path" value="areas/health.md">"#),
        "{body}"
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
