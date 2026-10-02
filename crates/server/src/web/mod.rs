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

pub mod nav;
pub mod render;

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{StatusCode, Uri};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use kbmcp_auth::{AuthError, ShareStore};
use kbmcp_domain::frontmatter::Frontmatter;
use kbmcp_storage::fs::Root;
use kbmcp_storage::index::{DueRange, Index, ListFilters, SearchFilters, TaskRow};
use maud::{DOCTYPE, Markup, PreEscaped, html};
use serde::Deserialize;

use nav::{Entry, search_form, sidebar};
use render::{HIGHLIGHT_CSS, Tier, first_heading, link_map, markdown_to_html, url_path_of};

/// Ceiling on the notes loaded for the sidebar.
///
/// ponytail: every owner page loads every indexed note (titles come from the
/// stored body) to draw the tree. Fine for hundreds of notes; past a few
/// thousand, store the title in its own index column and cache the tree.
const INDEX_LIMIT: i64 = 5_000;

const SEARCH_LIMIT: i64 = 50;
const TASK_LIMIT: i64 = 50;
const UPCOMING_DAYS: i32 = 7;

/// Belt-and-braces alongside the `<meta name="robots">` tag: a crawler that
/// never parses the body still sees the header.
const ROBOTS_HEADER: (&str, &str) = ("x-robots-tag", "noindex, nofollow");

#[derive(Clone)]
pub struct WebState {
    pub index: Arc<Index>,
    pub root: Arc<Root>,
    pub shares: ShareStore,
    /// IANA zone deciding which day "today" is for the home page's tasks.
    pub timezone: String,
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
        .route("/search", get(search_page))
        .route("/s/{id}", get(shared_page))
        .fallback_service(get(page).with_state(state.clone()))
        .with_state(state)
}

// --- handlers ------------------------------------------------------------

async fn index_page(State(state): State<WebState>) -> Response {
    let Some(entries) = load_entries(&state.index).await else {
        return internal_error();
    };

    let today = kbmcp_tools::journal::get_today::today_in_tz(&state.timezone);
    let ranges = [
        ("Overdue", DueRange::Overdue(today.clone())),
        (
            "Today and next 7 days",
            DueRange::Upcoming(today, UPCOMING_DAYS),
        ),
    ];
    let mut task_groups = Vec::new();
    for (label, range) in ranges {
        match state.index.tasks_due(&range, TASK_LIMIT, false).await {
            Ok(tasks) if !tasks.is_empty() => task_groups.push((label, tasks)),
            Ok(_) => {}
            Err(err) => {
                tracing::error!(%err, "web: listing due tasks failed");
                return internal_error();
            }
        }
    }

    let active: Vec<&Entry> = entries
        .iter()
        .filter(|e| e.kind == "project" && e.status.as_deref() == Some("active"))
        .collect();

    let body = html! {
        h1 { "Knowledge base" }
        (search_form(""))
        section {
            h2 { "Active projects" }
            @if active.is_empty() {
                p ."muted" { "None." }
            } @else {
                ul ."cards" {
                    @for project in &active {
                        li {
                            a href=(url_path_of(&project.path)) { (project.title) }
                            (tag_list(&project.tags))
                        }
                    }
                }
            }
        }
        section {
            h2 { "Tasks" }
            @if task_groups.is_empty() {
                p ."muted" { "Nothing due." }
            }
            @for (label, tasks) in &task_groups {
                h3 { (label) }
                ul ."tasks" {
                    @for task in tasks {
                        li { (task_item(task, &entries)) }
                    }
                }
            }
        }
    };

    owner_response(shell(
        "Knowledge base",
        body,
        None,
        Some(sidebar(&entries, "")),
    ))
}

#[derive(Deserialize)]
struct SearchParams {
    #[serde(default)]
    q: String,
}

async fn search_page(
    State(state): State<WebState>,
    Query(params): Query<SearchParams>,
) -> Response {
    let Some(entries) = load_entries(&state.index).await else {
        return internal_error();
    };
    let query = params.q.trim();
    let hits = match state
        .index
        .search(query, &SearchFilters::default(), SEARCH_LIMIT)
        .await
    {
        Ok(hits) => hits,
        Err(err) => {
            tracing::error!(%err, "web: search failed");
            return internal_error();
        }
    };

    let body = html! {
        h1 { "Search" }
        (search_form(query))
        @if !query.is_empty() && hits.is_empty() {
            p ."muted" { "No matches." }
        }
        ul ."results" {
            @for hit in &hits {
                li {
                    a href=(url_path_of(&hit.path)) { (title_of(&entries, &hit.path)) }
                    " " span ."muted" { (hit.path) }
                    p { (PreEscaped(highlight_snippet(&hit.snippet))) }
                }
            }
        }
    };

    owner_response(shell("Search", body, None, Some(sidebar(&entries, ""))))
}

async fn page(State(state): State<WebState>, uri: Uri) -> Response {
    let requested = decode_path(uri.path());
    let Some(vault_path) = state.root.resolve_markdown(&requested) else {
        return not_found();
    };

    let Some((frontmatter, body)) = read_page(&state.root, &vault_path) else {
        return not_found();
    };

    // A page with plain-text wikilinks and no sidebar still reads fine;
    // failing the whole request over either would be worse.
    let entries = load_entries(&state.index).await.unwrap_or_default();
    let paths: Vec<String> = entries.iter().map(|e| e.path.clone()).collect();
    let links = link_map(&paths);

    let title = first_heading(&body).unwrap_or_else(|| url_path_of(&vault_path));
    let content = markdown_to_html(&body, Tier::Owner, &links);

    let header = html! {
        div."meta" {
            div."meta-path" { (vault_path) }
            (tag_list(&frontmatter.tags))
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
        Some(sidebar(&entries, &vault_path)),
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

    let markup = shell(&title, PreEscaped(content), Some(footer), None);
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

/// Every indexed note, for the sidebar and for titles. `None` (already
/// logged) when the index cannot be read.
async fn load_entries(index: &Index) -> Option<Vec<Entry>> {
    match index
        .list_entities_in(&[], &ListFilters::default(), None, INDEX_LIMIT)
        .await
    {
        Ok(page) => Some(page.items.into_iter().map(Entry::from).collect()),
        Err(err) => {
            tracing::error!(%err, "web: listing entities failed");
            None
        }
    }
}

fn title_of(entries: &[Entry], path: &str) -> String {
    entries
        .iter()
        .find(|e| e.path == path)
        .map_or_else(|| path.to_owned(), |e| e.title.clone())
}

fn tag_list(tags: &[String]) -> Markup {
    html! {
        @if !tags.is_empty() {
            ul."tags" {
                @for tag in tags { li { (tag) } }
            }
        }
    }
}

fn task_item(task: &TaskRow, entries: &[Entry]) -> Markup {
    html! {
        (task.text_normalized)
        " "
        span ."muted" {
            @if let Some(due) = &task.due { (due) " · " }
            a href=(url_path_of(&task.file_path)) { (title_of(entries, &task.file_path)) }
        }
    }
}

/// FTS snippets are raw note text with `<mark>` inserted around matches.
/// Escape all of it, then let only the marks back through.
fn highlight_snippet(snippet: &str) -> String {
    html! { (snippet) }
        .into_string()
        .replace("&lt;mark&gt;", "<mark>")
        .replace("&lt;/mark&gt;", "</mark>")
}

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

/// One stylesheet, inlined rather than served as an asset route so
/// there is nothing extra to ship in the image or cache-bust.
const STYLE: &str = r#"
:root { color-scheme: light dark; --fg: #1a1a1a; --bg: #fdfdfc; --muted: #666; --rule: #e2e2df; --link: #0b57d0; --side: #f6f6f4; }
:root[data-theme=light] { color-scheme: light; }
@media (prefers-color-scheme: dark) {
  :root:not([data-theme=light]) { --fg: #e6e6e3; --bg: #16181a; --muted: #9a9a95; --rule: #2e3134; --link: #8ab4f8; --side: #1c1f22; }
}
:root[data-theme=dark] { color-scheme: dark; --fg: #e6e6e3; --bg: #16181a; --muted: #9a9a95; --rule: #2e3134; --link: #8ab4f8; --side: #1c1f22; }
* { box-sizing: border-box; }
body { margin: 0; background: var(--bg); color: var(--fg);
  font: 16px/1.6 -apple-system, BlinkMacSystemFont, "Segoe UI", system-ui, sans-serif; overflow-wrap: break-word; }
main { margin: 0 auto; padding: 2rem 1rem 4rem; max-width: 46rem; min-width: 0; }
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
mark { background: color-mix(in srgb, #f5c400 40%, transparent); color: inherit; }
.muted { color: var(--muted); font-size: 0.85rem; }
.meta { margin-bottom: 2rem; padding-bottom: 1rem; border-bottom: 1px solid var(--rule); color: var(--muted); font-size: 0.85rem; }
.meta-path { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; }
.tags { list-style: none; display: inline-flex; flex-wrap: wrap; gap: 0.4rem; margin: 0.5rem 0; padding: 0; font-size: 0.8rem; color: var(--muted); }
.tags li { padding: 0.05rem 0.5rem; border: 1px solid var(--rule); border-radius: 999px; }
.cards, .results, .tasks { list-style: none; padding: 0; }
.cards > li { display: flex; flex-wrap: wrap; align-items: center; gap: 0 0.75rem; padding: 0.4rem 0; border-bottom: 1px solid var(--rule); }
.results > li { margin-bottom: 1.25rem; }
.results p { margin: 0.25rem 0 0; font-size: 0.9rem; }
.tasks li { padding: 0.2rem 0; }
.search input { width: 100%; padding: 0.4rem 0.6rem; font: inherit; color: inherit; background: var(--bg);
  border: 1px solid var(--rule); border-radius: 6px; }
main > .search { margin-bottom: 1.5rem; }
footer { margin-top: 4rem; padding-top: 1rem; border-top: 1px solid var(--rule); color: var(--muted); font-size: 0.85rem; }
.layout { display: grid; grid-template-columns: 17rem minmax(0, 1fr); min-height: 100vh; }
.layout > main { grid-column: 2; grid-row: 1; width: 100%; }
.sidebar { grid-column: 1; grid-row: 1; position: sticky; top: 0; height: 100vh; overflow-y: auto;
  padding: 1rem 0.75rem 3rem; background: var(--side); border-right: 1px solid var(--rule); font-size: 0.9rem; line-height: 1.45; }
.sidebar .home { display: block; margin-bottom: 0.75rem; font-weight: 600; color: inherit; text-decoration: none; }
.sidebar .search { margin-bottom: 0.75rem; }
.sidebar ul { list-style: none; margin: 0; padding-left: 0.9rem; }
.sidebar > details > ul { padding-left: 0.25rem; }
.sidebar summary { cursor: pointer; padding: 0.1rem 0; }
.sidebar > details > summary { font-weight: 600; margin-top: 0.5rem; }
.sidebar li > a { display: block; padding: 0.1rem 0; }
.sidebar summary > a, .sidebar summary > span { display: inline; }
.sidebar a { color: inherit; text-decoration: none; }
.sidebar a:hover { text-decoration: underline; }
.sidebar a[aria-current] { color: var(--link); font-weight: 600; }
.menu-link { display: none; }
:root[data-wide] main { max-width: none; }
.controls { display: flex; gap: 0.4rem; margin-bottom: 0.75rem; }
.controls button { flex: 1; padding: 0.2rem 0.4rem; font: inherit; font-size: 0.8rem; color: var(--muted); background: transparent;
  border: 1px solid var(--rule); border-radius: 6px; cursor: pointer; }
.controls button[aria-pressed=true] { color: var(--fg); border-color: var(--muted); }
@media (max-width: 50rem) {
  .layout { display: block; }
  .sidebar { position: static; height: auto; border-right: 0; border-top: 1px solid var(--rule); }
  .menu-link { display: inline-block; margin-bottom: 1rem; font-size: 0.9rem; }
}
"#;

/// Owner-tier display preferences live in `localStorage` and surface as
/// attributes on `<html>`: `data-theme` (absent = follow the OS) and
/// `data-wide`. Storage can be unavailable (private windows), hence the
/// `try`s: the page then simply follows the defaults.
const APPLY_PREFS: &str = "try{const d=document.documentElement,t=localStorage.getItem('theme');\
if(t)d.dataset.theme=t;if(localStorage.getItem('wide'))d.dataset.wide=''}catch(e){}";

/// Wires the sidebar's buttons, which stay `hidden` without JavaScript.
const CONTROLS: &str = r#"(() => {
  const root = document.documentElement;
  const theme = document.getElementById('theme-toggle');
  const wide = document.getElementById('wide-toggle');
  const store = (key, value) => {
    try { value ? localStorage.setItem(key, value) : localStorage.removeItem(key); } catch (e) {}
  };
  const sync = () => {
    theme.textContent = 'Theme: ' + (root.dataset.theme || 'auto');
    wide.setAttribute('aria-pressed', root.hasAttribute('data-wide'));
  };
  theme.onclick = () => {
    const next = { light: 'dark', dark: '' }[root.dataset.theme] ?? 'light';
    if (next) root.dataset.theme = next; else delete root.dataset.theme;
    store('theme', next);
    sync();
  };
  wide.onclick = () => {
    store('wide', root.toggleAttribute('data-wide') ? '1' : '');
    sync();
  };
  theme.hidden = wide.hidden = false;
  sync();
})();"#;

/// Owner pages pass the sidebar; the share tier passes `None` and gets a bare
/// single column with no way into the rest of the vault.
fn shell(title: &str, body: Markup, footer: Option<Markup>, nav: Option<Markup>) -> Markup {
    let main = html! {
        main {
            // The sidebar follows the content in source order, so on a narrow
            // screen it lands below the page and this link jumps to it.
            @if nav.is_some() { a ."menu-link" href="#nav" { "Menu ↓" } }
            (body)
            @if let Some(footer) = footer { (footer) }
        }
    };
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
                style { (PreEscaped(STYLE)) (PreEscaped(HIGHLIGHT_CSS.as_str())) }
                // Before first paint, so a stored choice never flashes the
                // other theme.
                @if nav.is_some() { script { (PreEscaped(APPLY_PREFS)) } }
            }
            body {
                @match nav {
                    Some(nav) => {
                        div ."layout" { (main) (nav) }
                        script { (PreEscaped(CONTROLS)) }
                    },
                    None => (main),
                }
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
    fn snippets_keep_marks_but_escape_note_markup() {
        let out = highlight_snippet("a <script>x</script> <mark>hit</mark>");
        assert_eq!(out, "a &lt;script&gt;x&lt;/script&gt; <mark>hit</mark>");
    }

    #[test]
    fn shell_escapes_the_title() {
        let markup = shell("<script>", html! {}, None, None).into_string();
        assert!(!markup.contains("<title><script>"), "{markup}");
        assert!(markup.contains("&lt;script&gt;"), "{markup}");
    }
}
