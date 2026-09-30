//! Read-only HTML surface: owner browse and single-page share links.
//!
//! Two access tiers, no third:
//!
//! - **Owner** (`GET /`, `GET /<vault path>`) — every page, rendered
//!   read-only. There is **no in-process authentication**; access control is
//!   the edge's job. See [`crate::config::WebSettings`] for the contract.
//! - **Share** (`GET /s/<id>`) — one page, unauthenticated by design.
//!   Authorization is the existence of a non-revoked registry row.
//!
//! Nothing here writes: the routes read the working tree on every request, so
//! a page reflects whatever Obsidian (or the write pipeline, or auto-pull)
//! last left on disk.

pub mod render;

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path as AxumPath, State};
use axum::http::{StatusCode, Uri};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use kbmcp_auth::{AuthError, ShareStore};
use kbmcp_domain::frontmatter::Frontmatter;
use kbmcp_storage::fs::Root;
use kbmcp_storage::index::{Index, ListFilters};
use maud::{DOCTYPE, Markup, PreEscaped, html};

use render::{Tier, first_heading, link_map, markdown_to_html, url_path_of};

/// Ceiling on the owner index listing.
///
/// ponytail: a flat alphabetical list is right for a KB of a few dozen notes
/// and wrong for a few hundred. The upgrade path is a tree plus a search box,
/// both backed by the same index — deliberately deferred, not unforeseen.
const INDEX_LIMIT: i64 = 5_000;

/// Belt-and-braces alongside the `<meta name="robots">` tag: a crawler that
/// never parses the body still sees the header.
const ROBOTS_HEADER: (&str, &str) = ("x-robots-tag", "noindex, nofollow");

#[derive(Clone)]
pub struct WebState {
    pub index: Arc<Index>,
    pub root: Arc<Root>,
    pub shares: ShareStore,
}

/// Routes for the HTML surface, merged into the main router when
/// `web.enabled` is set. The owner page view is a fallback so that
/// `/healthz`, `/readyz`, `/mcp`, `/s`, and `/.well-known` keep precedence.
/// The fallback is a `get` method router rather than a bare handler: nothing
/// here is writable, so a `POST` to an arbitrary path answers 405 instead of
/// rendering a page.
pub fn routes(state: WebState) -> Router {
    Router::new()
        .route("/", get(index_page))
        .route("/s/{id}", get(shared_page))
        .fallback_service(get(page).with_state(state.clone()))
        .with_state(state)
}

// --- handlers ------------------------------------------------------------

async fn index_page(State(state): State<WebState>) -> Response {
    let listing = state
        .index
        .list_entities_in(&[], &ListFilters::default(), None, INDEX_LIMIT)
        .await;

    let entities = match listing {
        Ok(page) => page.items,
        Err(err) => {
            tracing::error!(%err, "web: listing entities for the index page failed");
            return internal_error();
        }
    };

    // `list_entities_in` sorts by path, so grouping by kind while preserving
    // encounter order keeps each group alphabetical for free.
    let mut groups: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for entity in entities {
        let title = entity.slug.clone();
        let url = url_path_of(&entity.path);
        match groups.iter_mut().find(|(kind, _)| *kind == entity.kind) {
            Some((_, items)) => items.push((title, url)),
            None => groups.push((entity.kind.clone(), vec![(title, url)])),
        }
    }

    let body = html! {
        h1 { "Knowledge base" }
        @for (kind, items) in &groups {
            section {
                h2 { (kind) }
                ul {
                    @for (title, url) in items {
                        li { a href=(url) { (title) } }
                    }
                }
            }
        }
    };

    owner_response(shell("Knowledge base", body, None))
}

async fn page(State(state): State<WebState>, uri: Uri) -> Response {
    let requested = decode_path(uri.path());
    let Some(vault_path) = state.root.resolve_markdown(&requested) else {
        return not_found();
    };

    let Some((frontmatter, body)) = read_page(&state.root, &vault_path) else {
        return not_found();
    };

    let links = match state.index.all_entity_paths().await {
        Ok(paths) => link_map(&paths),
        Err(err) => {
            // A page with plain-text wikilinks still reads fine; failing the
            // whole request over the link map would be worse.
            tracing::warn!(%err, "web: could not load entity paths, wikilinks degrade to text");
            link_map(&[])
        }
    };

    let title = first_heading(&body).unwrap_or_else(|| url_path_of(&vault_path));
    let content = markdown_to_html(&body, Tier::Owner, &links);

    let header = html! {
        div."meta" {
            div."meta-path" { (vault_path) }
            @if !frontmatter.tags.is_empty() {
                ul."tags" {
                    @for tag in &frontmatter.tags {
                        li { (tag) }
                    }
                }
            }
            @if let Some(status) = &frontmatter.status { div { "status: " (status) } }
            @if let Some(started) = &frontmatter.started { div { "started: " (started) } }
            @if let Some(captured) = &frontmatter.captured { div { "captured: " (captured) } }
        }
    };

    let markup = shell(
        &title,
        html! {
            (header)
            (PreEscaped(content))
        },
        None,
    );

    view_counted(Tier::Owner, &vault_path);
    owner_response(markup)
}

async fn shared_page(State(state): State<WebState>, AxumPath(id): AxumPath<String>) -> Response {
    // Every failure below — unknown id, revoked link, malformed id, deleted
    // file — returns the byte-identical 404 produced by `not_found`. The
    // reason is recorded in metrics and logs only, so nobody can probe which
    // links or pages exist.
    let record = match state.shares.verify(&id).await {
        Ok(record) => record,
        Err(err) => {
            let reason = match err {
                AuthError::Unknown => "unknown",
                AuthError::Revoked => "revoked",
                AuthError::Malformed => "malformed",
                _ => "internal",
            };
            share_failure(reason);
            return not_found();
        }
    };

    let Some((_frontmatter, body)) = read_page(&state.root, &record.path) else {
        share_failure("missing_file");
        return not_found();
    };

    let title = first_heading(&body).unwrap_or_else(|| "Shared note".to_owned());
    // Share tier renders no vault metadata at all: no tags, no dates, no path.
    let content = markdown_to_html(&body, Tier::Share, &link_map(&[]));

    let footer = html! {
        footer {
            p { "A shared page from someone's knowledge base." }
        }
    };

    view_counted(Tier::Share, &record.path);

    let markup = shell(&title, PreEscaped(content), Some(footer));
    (
        StatusCode::OK,
        [
            ROBOTS_HEADER,
            // Never let an intermediary keep a copy of a page whose link may
            // be revoked a minute from now.
            ("cache-control", "no-store"),
        ],
        Html(markup.into_string()),
    )
        .into_response()
}

// --- helpers -------------------------------------------------------------

fn read_page(root: &Root, vault_path: &str) -> Option<(Frontmatter, String)> {
    let abs = root.resolve(vault_path).ok()?;
    let raw = root.read(&abs).ok()?;
    kbmcp_domain::frontmatter::parse(&raw).ok()
}

/// Percent-decode a URI path. Traversal is not this function's problem:
/// every decoded path goes through `Root::resolve_markdown`, which rejects
/// `..` components and anything canonicalizing outside the root.
fn decode_path(path: &str) -> String {
    percent_encoding::percent_decode_str(path)
        .decode_utf8_lossy()
        .into_owned()
}

fn owner_response(markup: Markup) -> Response {
    (StatusCode::OK, [ROBOTS_HEADER], Html(markup.into_string())).into_response()
}

/// The single 404 every miss returns, on both tiers.
fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        [("content-type", "text/plain; charset=utf-8")],
        "Not found\n",
    )
        .into_response()
}

fn internal_error() -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        [("content-type", "text/plain; charset=utf-8")],
        "Internal error\n",
    )
        .into_response()
}

fn view_counted(tier: Tier, path: &str) {
    // Path cardinality is bounded by the size of the KB.
    metrics::counter!(
        "kbmcp_share_views_total",
        "tier" => tier.as_label(),
        "path" => path.to_owned(),
    )
    .increment(1);
}

fn share_failure(reason: &'static str) {
    tracing::debug!(reason, "web: share link lookup failed");
    metrics::counter!("kbmcp_share_lookup_failures_total", "reason" => reason).increment(1);
}

// --- templates -----------------------------------------------------------

/// One classless stylesheet, inlined rather than served as an asset route so
/// there is nothing extra to ship in the image or cache-bust.
const STYLE: &str = r#"
:root { color-scheme: light dark; --fg: #1a1a1a; --bg: #fdfdfc; --muted: #666; --rule: #e2e2df; --link: #0b57d0; }
@media (prefers-color-scheme: dark) {
  :root { --fg: #e6e6e3; --bg: #16181a; --muted: #9a9a95; --rule: #2e3134; --link: #8ab4f8; }
}
* { box-sizing: border-box; }
body { margin: 0 auto; padding: 2rem 1rem 4rem; max-width: 42rem; background: var(--bg); color: var(--fg);
  font: 16px/1.6 -apple-system, BlinkMacSystemFont, "Segoe UI", system-ui, sans-serif; overflow-wrap: break-word; }
a { color: var(--link); }
h1, h2, h3, h4 { line-height: 1.25; margin: 2rem 0 0.75rem; }
h1 { margin-top: 0; }
hr { border: 0; border-top: 1px solid var(--rule); }
code, pre { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 0.9em; }
pre { padding: 0.75rem; overflow-x: auto; background: color-mix(in srgb, var(--fg) 6%, transparent); border-radius: 6px; }
blockquote { margin: 1rem 0; padding-left: 1rem; border-left: 3px solid var(--rule); color: var(--muted); }
table { border-collapse: collapse; display: block; overflow-x: auto; }
th, td { border: 1px solid var(--rule); padding: 0.35rem 0.6rem; text-align: left; }
img { max-width: 100%; }
input[type=checkbox] { margin-right: 0.4rem; }
.meta { margin-bottom: 2rem; padding-bottom: 1rem; border-bottom: 1px solid var(--rule); color: var(--muted); font-size: 0.85rem; }
.meta-path { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; }
.tags { list-style: none; display: flex; flex-wrap: wrap; gap: 0.4rem; margin: 0.5rem 0; padding: 0; }
.tags li { padding: 0.05rem 0.5rem; border: 1px solid var(--rule); border-radius: 999px; }
section ul { padding-left: 1.2rem; }
footer { margin-top: 4rem; padding-top: 1rem; border-top: 1px solid var(--rule); color: var(--muted); font-size: 0.85rem; }
"#;

fn shell(title: &str, body: Markup, footer: Option<Markup>) -> Markup {
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                // Both tiers: a link pasted into a service that prefetches
                // URLs must not put the note into an index.
                meta name="robots" content="noindex, nofollow";
                title { (title) }
                style { (PreEscaped(STYLE)) }
            }
            body {
                main { (body) }
                @if let Some(footer) = footer { (footer) }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_path_handles_percent_escapes() {
        assert_eq!(decode_path("/reference/a%20note"), "/reference/a note");
        assert_eq!(decode_path("/areas/health"), "/areas/health");
    }

    #[test]
    fn shell_escapes_the_title() {
        let markup = shell("<script>", html! {}, None).into_string();
        assert!(!markup.contains("<title><script>"), "{markup}");
        assert!(markup.contains("&lt;script&gt;"), "{markup}");
    }
}
