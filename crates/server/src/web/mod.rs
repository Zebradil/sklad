//! HTML surface: owner browse and single-page share links.
//!
//! Two access tiers, no third:
//!
//! - **Owner** (`GET /`, `GET /<vault path>`) — every page, rendered
//!   read-only. There is **no in-process authentication**; access control is
//!   the edge's job. See [`crate::config::WebSettings`] for the contract.
//! - **Share** (`GET /s/<id>`) — one page, unauthenticated by design.
//!   Authorization is the existence of a non-revoked registry row.
//!
//! Nothing here writes to the knowledge base: the routes read the working
//! tree on every request, so a page reflects whatever Obsidian (or the write
//! pipeline, or auto-pull) last left on disk. The one thing the owner tier
//! can change is the share registry — see [`links`].

pub mod assets;
pub mod home;
pub mod links;
pub mod nav;
pub mod render;

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{StatusCode, Uri};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use kbmcp_auth::{AuthError, ShareStore};
use kbmcp_domain::frontmatter::Frontmatter;
use kbmcp_storage::fs::Root;
use kbmcp_storage::index::{Index, ListFilters, SearchFilters};
use maud::{DOCTYPE, Markup, PreEscaped, html};
use serde::Deserialize;

use assets::STYLESHEET_URL;
use home::Home;
use nav::{Entry, ICON_MENU, brand, folder_label, search_form, section_label, sidebar};
use render::{Tier, first_heading, link_map, render, url_path_of, without_first_heading};

/// Ceiling on the notes loaded for the sidebar.
///
/// ponytail: every owner page loads every indexed note (titles come from the
/// stored body) to draw the tree. Fine for hundreds of notes; past a few
/// thousand, store the title in its own index column and cache the tree.
const INDEX_LIMIT: i64 = 5_000;

const SEARCH_LIMIT: i64 = 50;
/// Ceiling on the open tasks the home page counts and lists.
const OPEN_TASK_LIMIT: i64 = 5_000;

/// Belt-and-braces alongside the `<meta name="robots">` tag: a crawler that
/// never parses the body still sees the header.
const ROBOTS_HEADER: (&str, &str) = ("x-robots-tag", "noindex, nofollow");

#[derive(Clone)]
pub struct WebState {
    pub index: Arc<Index>,
    pub root: Arc<Root>,
    pub shares: ShareStore,
    /// Public origin share URLs are built from (`<base>/s/<id>`).
    pub public_base_url: String,
    /// IANA zone deciding which day "today" is for the home page's tasks.
    pub timezone: String,
}

/// Routes for the HTML surface, merged into the main router when
/// `web.enabled` is set. The owner page view is a fallback so that
/// `/healthz`, `/readyz`, `/mcp`, `/s`, and `/.well-known` keep precedence.
/// The fallback is a `get` method router rather than a bare handler: notes are
/// not writable, so a `POST` to an arbitrary path answers 405 instead of
/// rendering a page.
pub fn routes(state: WebState) -> Router {
    Router::new()
        .route("/", get(index_page))
        .route("/search", get(search_page))
        .route("/links", get(links::list_page).post(links::create))
        .route("/links/{id}/revoke", post(links::revoke))
        .route("/s/{id}", get(shared_page))
        .route("/s/assets/{name}", get(assets::asset))
        .fallback_service(get(page).with_state(state.clone()))
        .with_state(state)
}

// --- handlers ------------------------------------------------------------

async fn index_page(State(state): State<WebState>) -> Response {
    let Some(entries) = load_entries(&state.index).await else {
        return internal_error();
    };
    let open = match state.index.open_tasks(OPEN_TASK_LIMIT).await {
        Ok(tasks) => tasks,
        Err(err) => {
            tracing::error!(%err, "web: listing open tasks failed");
            return internal_error();
        }
    };
    let paths: Vec<String> = entries.iter().map(|e| e.path.clone()).collect();
    let links = link_map(&paths);
    let tz = time_zone(&state.timezone);

    let body = html! {
        div ."wrap" {
            (Home {
                entries: &entries,
                open: &open,
                today: today(&state.timezone),
                tz: &tz,
                links: &links,
            }.render())
        }
    };

    owner_response(owner_shell("Knowledge base", body, sidebar(&entries, "")))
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
        div ."wrap narrow search-page" {
            h1 { "Search" }
            (search_form(query, false))
            @if !query.is_empty() {
                p ."eyebrow" {
                    @if hits.is_empty() { "No matches." } @else {
                        (hits.len()) (if hits.len() == 1 { " result" } else { " results" })
                    }
                }
            }
            ul ."results" {
                @for hit in &hits {
                    li {
                        a href=(url_path_of(&hit.path)) { (title_of(&entries, &hit.path)) }
                        span ."path" { (hit.path) }
                        p { (PreEscaped(highlight_snippet(&hit.snippet))) }
                    }
                }
            }
        }
    };

    owner_response(owner_shell("Search", body, sidebar(&entries, "")))
}

/// Notes with fewer headings than this get no "On this page" outline.
const OUTLINE_MIN: usize = 3;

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
    // The title is drawn above the metadata, so the note's own `# heading`
    // is not rendered a second time.
    let rendered = render(
        &without_first_heading(&body),
        Tier::Owner,
        &links,
        &vault_path,
    );
    let open_tasks = body
        .lines()
        .filter_map(kbmcp_domain::tasks::parse_line)
        .filter(|t| !t.done && !t.cancelled)
        .count();
    let tz = time_zone(&state.timezone);
    let updated = entries
        .iter()
        .find(|e| e.path == vault_path)
        .and_then(|e| jiff::Timestamp::from_second(e.mtime).ok())
        .map(|t| t.to_zoned_datetime(tz.clone()).date());
    let today = today(&state.timezone);
    let has_outline = rendered.outline.len() >= OUTLINE_MIN;
    // A page whose share panel cannot list its links still reads fine.
    let shares: Vec<_> = match state.shares.list(true).await {
        Ok(all) => all.into_iter().filter(|s| s.path == vault_path).collect(),
        Err(err) => {
            tracing::warn!(%err, "web: listing share links failed");
            Vec::new()
        }
    };
    // Set by the redirect after minting: open the panel on that link.
    let marked = uri
        .query()
        .and_then(|q| q.split('&').find_map(|p| p.strip_prefix("link=")));

    let content = html! {
        div ."wrap" {
            (breadcrumbs(&entries, &vault_path, &title))
            header ."note-head" {
                div ."title-row" {
                    h1 { (title) }
                    (links::share_panel(&state, &vault_path, &shares, marked))
                }
                div ."facts" {
                    @if let Some(status) = &frontmatter.status {
                        span ."pill" ."active"[status == "active"] { (status) }
                    }
                    @if let Some(started) = &frontmatter.started {
                        span { "Started " strong { (pretty_date(started)) } }
                    }
                    @if let Some(captured) = &frontmatter.captured {
                        span { "Captured " strong { (pretty_date(captured)) } }
                    }
                    @if let Some(updated) = updated {
                        span { "Updated " strong { time datetime=(updated) { (relative_day(updated, today)) } } }
                    }
                    @if open_tasks > 0 {
                        span { strong { (open_tasks) } (if open_tasks == 1 { " open task" } else { " open tasks" }) }
                    }
                    span ."mono" { (vault_path) }
                }
                (tag_list(&frontmatter.tags))
            }
            div ."page" ."no-toc"[!has_outline] {
                article ."prose" { (PreEscaped(&rendered.html)) }
                @if has_outline {
                    aside ."toc" aria-label="On this page" {
                        p ."eyebrow" { "On this page" }
                        ol {
                            @for h in &rendered.outline {
                                li class=[(h.level > 2).then_some("sub")] { a href={ "#" (h.id) } { (h.text) } }
                            }
                        }
                    }
                }
            }
        }
    };

    let markup = owner_shell(&title, content, sidebar(&entries, &vault_path));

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
    let content = render(&body, Tier::Share, &link_map(&[]), "").html;

    view_counted(Tier::Share, &record.path);

    let markup = share_shell(&title, PreEscaped(content));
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

/// "Home / Projects / Leave GitHub / <title>": the section, then each
/// ancestor folder, linked when it is a folder note.
fn breadcrumbs(entries: &[Entry], vault_path: &str, title: &str) -> Markup {
    let key = url_path_of(vault_path);
    let key = key.trim_start_matches('/');
    let parts: Vec<&str> = key.split('/').collect();
    let ancestors: Vec<String> = (1..parts.len()).map(|n| parts[..n].join("/")).collect();
    html! {
        nav ."crumbs" aria-label="Breadcrumb" {
            a href="/" { "Home" }
            @for (i, prefix) in ancestors.iter().enumerate() {
                span aria-hidden="true" { "/" }
                @let index = format!("{prefix}/index.md");
                @if i == 0 {
                    span { (section_label(prefix).map_or_else(|| folder_label(prefix), str::to_owned)) }
                } @else if let Some(entry) = entries.iter().find(|e| e.path == index) {
                    a href=(url_path_of(&entry.path)) { (entry.title) }
                } @else {
                    span { (folder_label(prefix)) }
                }
            }
            span aria-hidden="true" { "/" }
            span aria-current="page" { (title) }
        }
    }
}

fn time_zone(name: &str) -> TimeZone {
    TimeZone::get(name).unwrap_or(TimeZone::UTC)
}

/// Today in the configured zone, the same day `journal_get_today` reports.
fn today(tz_name: &str) -> Date {
    kbmcp_tools::journal::get_today::today_in_tz(tz_name)
        .parse()
        .unwrap_or_else(|_| jiff::ZonedDateTime::now().date())
}

/// `2026-10-02` → `2 Oct 2026`; anything else as written.
fn pretty_date(value: &str) -> String {
    value.parse::<Date>().map_or_else(
        |_| value.to_owned(),
        |d| d.strftime("%-d %b %Y").to_string(),
    )
}

fn relative_day(date: Date, today: Date) -> String {
    match date.until(today).map_or(0, |s| s.get_days()) {
        ..=0 => "today".to_owned(),
        1 => "yesterday".to_owned(),
        n @ 2..14 => format!("{n} days ago"),
        _ => date.strftime("%-d %b %Y").to_string(),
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

/// Display preferences live in `localStorage` and surface as
/// attributes on `<html>`: `data-theme` (absent = follow the OS) and
/// `data-wide`. Storage can be unavailable (private windows), hence the
/// `try`s: the page then simply follows the defaults.
const APPLY_PREFS: &str = "try{const d=document.documentElement,t=localStorage.getItem('theme');\
if(t)d.dataset.theme=t;if(localStorage.getItem('wide'))d.dataset.wide=''}catch(e){}";

/// Theme and width switches, the `/` search shortcut, the phone menu, the
/// outline's current-section mark, and the share links' copy buttons.
const CONTROLS: &str = include_str!("controls.js");

fn head(title: &str) -> Markup {
    html! {
        head {
            meta charset="utf-8";
            meta name="viewport" content="width=device-width, initial-scale=1";
            // Both tiers: a link pasted into a service that prefetches
            // URLs must not put the note into an index.
            meta name="robots" content="noindex, nofollow";
            title { (title) }
            link rel="stylesheet" href=(STYLESHEET_URL.as_str());
            // Before first paint, so a stored choice never flashes the
            // other theme.
            script { (PreEscaped(APPLY_PREFS)) }
        }
    }
}

/// Owner pages: a sidebar beside the content. On a phone the sidebar is an
/// off-canvas menu behind the top bar's "Menu" link.
fn owner_shell(title: &str, body: Markup, nav: Markup) -> Markup {
    html! {
        (DOCTYPE)
        html lang="en" {
            (head(title))
            body {
                div ."layout" {
                    header ."topbar" {
                        (brand())
                        a ."menu" href="#nav" aria-controls="nav" { (ICON_MENU) "Menu" }
                    }
                    main #main { (body) }
                    (nav)
                }
                script { (PreEscaped(CONTROLS)) }
            }
        }
    }
}

const ICON_LINK: PreEscaped<&str> = PreEscaped(
    r#"<svg aria-hidden="true" width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M10 13a5 5 0 0 0 7.5.5l3-3a5 5 0 0 0-7-7l-1.7 1.7"/><path d="M14 11a5 5 0 0 0-7.5-.5l-3 3a5 5 0 0 0 7 7l1.7-1.7"/></svg>"#,
);

/// Share pages: the note alone, no way into the rest of the vault. The only
/// script is the page's own controls; note content never carries any.
fn share_shell(title: &str, content: Markup) -> Markup {
    html! {
        (DOCTYPE)
        html lang="en" {
            (head(title))
            body ."shared" {
                header ."share-bar" { div { (ICON_LINK) "Shared note · read-only" (nav::controls()) } }
                main { article ."prose" { (content) } }
                footer {
                    div {
                        "Shared from a private knowledge base. Links to other notes are not included \u{2014} they appear as "
                        span ."xref" { "dotted text" }
                        "."
                    }
                }
                script { (PreEscaped(CONTROLS)) }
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
        let markup = owner_shell("<script>", html! {}, html! {}).into_string();
        assert!(!markup.contains("<title><script>"), "{markup}");
        assert!(markup.contains("&lt;script&gt;"), "{markup}");
        let markup = share_shell("<script>", html! {}).into_string();
        assert!(!markup.contains("<title><script>"), "{markup}");
    }

    #[test]
    fn breadcrumbs_link_folder_notes_and_name_plain_folders() {
        let entry = |path: &str, title: &str| Entry {
            path: path.to_owned(),
            kind: String::new(),
            status: None,
            tags: vec![],
            title: title.to_owned(),
            mtime: 0,
        };
        let entries = [entry("projects/big/index.md", "Big project")];
        let html = breadcrumbs(&entries, "projects/big/notes.md", "Notes").into_string();
        assert!(html.contains("<span>Projects</span>"), "{html}");
        assert!(
            html.contains(r#"<a href="/projects/big">Big project</a>"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<span aria-current="page">Notes</span>"#),
            "{html}"
        );

        let html = breadcrumbs(&entries, "reference/home-lab/dns.md", "DNS").into_string();
        assert!(html.contains("<span>Home lab</span>"), "{html}");

        // A folder note's own page does not list itself as an ancestor.
        let html = breadcrumbs(&entries, "projects/big/index.md", "Big project").into_string();
        assert_eq!(html.matches("Big project").count(), 1, "{html}");
    }
}
