//! Minting, listing, and revoking share links from the owner tier.
//!
//! The only writes the web surface makes, and they touch the share registry
//! alone — never the working tree. Like every owner route they rely on the
//! edge for authentication; what they add is a same-origin check, so a page
//! on another site cannot make the owner's browser mint or revoke links.
//!
//! Plain HTML forms answered with a redirect, so they work without script.
//! The script only adds copy buttons and a revoke confirmation.

use axum::Form;
use axum::extract::{Path as AxumPath, State};
use axum::http::header::{HOST, ORIGIN};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use maud::{Markup, html};
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use serde::Deserialize;
use sklad_auth::ShareRecord;

use super::nav::{Entry, sidebar};
use super::render::url_path_of;
use super::{
    ICON_LINK, WebState, entries, internal_error, not_found, owner_response, owner_shell,
    relative_day, time_zone, title_of, today,
};

/// Longest label accepted; it is a note to self, not a document.
const LABEL_MAX: usize = 200;

/// What a redirect target needs escaped to be a valid `Location` header:
/// vault paths may hold spaces and non-ASCII letters.
const LOCATION: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'}');

#[derive(Deserialize)]
pub(super) struct NewLink {
    path: String,
    label: String,
}

/// `POST /links`: hand back the live link already minted for this page and
/// label, or mint one. Answers by redirecting to the page with the share
/// panel open and the link marked.
pub(super) async fn create(
    State(state): State<WebState>,
    headers: HeaderMap,
    Form(form): Form<NewLink>,
) -> Response {
    if !same_origin(&headers) {
        return forbidden();
    }
    let Some(vault_path) = state
        .root
        .resolve_markdown(form.path.trim())
        .filter(|p| state.kb.snapshot().doc(p).is_some())
    else {
        return not_found();
    };
    let label = form.label.trim();
    if label.is_empty() || label.chars().count() > LABEL_MAX {
        return (
            StatusCode::BAD_REQUEST,
            [("content-type", "text/plain; charset=utf-8")],
            "A label of up to 200 characters is required\n",
        )
            .into_response();
    }

    let record = match state.shares.find_live(&vault_path, label).await {
        Ok(Some(record)) => record,
        Ok(None) => match state.shares.issue(&vault_path, Some(label)).await {
            Ok(record) => {
                tracing::info!(share_id = %record.id, path = %record.path, "share link minted from the web view");
                record
            }
            Err(err) => {
                tracing::error!(%err, "web: minting a share link failed");
                return internal_error();
            }
        },
        Err(err) => {
            tracing::error!(%err, "web: looking up share links failed");
            return internal_error();
        }
    };

    redirect(&format!(
        "{}?link={}#share",
        encode_path(&url_path_of(&vault_path)),
        record.id
    ))
}

#[derive(Deserialize)]
pub(super) struct Revoke {
    /// `list` to come back to `/links`; anything else returns to the page.
    #[serde(default)]
    back: String,
}

/// `POST /links/<id>/revoke`. Revoking twice, or an unknown id, is not an
/// error: either way the link does not work afterwards.
pub(super) async fn revoke(
    State(state): State<WebState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    Form(form): Form<Revoke>,
) -> Response {
    if !same_origin(&headers) {
        return forbidden();
    }
    let record = match state.shares.get(&id).await {
        Ok(record) => record,
        Err(err) => {
            tracing::error!(%err, "web: looking up a share link failed");
            return internal_error();
        }
    };
    match state.shares.revoke(&id).await {
        Ok(true) => tracing::info!(share_id = %id, "share link revoked from the web view"),
        Ok(false) => {}
        Err(err) => {
            tracing::error!(%err, "web: revoking a share link failed");
            return internal_error();
        }
    }

    match record {
        Some(record) if form.back != "list" => redirect(&format!(
            "{}#share",
            encode_path(&url_path_of(&record.path))
        )),
        _ => redirect("/links"),
    }
}

/// `GET /links`: every live link, newest first.
pub(super) async fn list_page(State(state): State<WebState>) -> Response {
    let s = state.kb.snapshot();
    let entries = entries(&s);
    let links = match state.shares.list(true).await {
        Ok(links) => links,
        Err(err) => {
            tracing::error!(%err, "web: listing share links failed");
            return internal_error();
        }
    };

    let body = html! {
        div ."wrap narrow" {
            h1 { "Shared links" }
            p ."muted" {
                "Live links, newest first. Revoking one stops it working at once."
            }
            @if links.is_empty() {
                p ."empty" { "Nothing is shared. Use " strong { "Share" } " on any note to get a link." }
            } @else {
                (link_list(&state, &links, Some(&entries), None))
            }
        }
    };

    owner_response(owner_shell(
        "Shared links",
        body,
        sidebar(&s.framework, &entries, ""),
    ))
}

/// The note page's "Share" button: a disclosure holding the form that mints
/// a link and the page's live links. `marked` is the link just minted.
pub(super) fn share_panel(
    state: &WebState,
    vault_path: &str,
    links: &[ShareRecord],
    marked: Option<&str>,
) -> Markup {
    html! {
        details #share ."share" open[marked.is_some()] {
            summary {
                (ICON_LINK) "Share"
                @if !links.is_empty() { span ."n" { (links.len()) } }
            }
            div ."share-panel" {
                form ."share-new" method="post" action="/links" {
                    input type="hidden" name="path" value=(vault_path);
                    input type="text" name="label" required maxlength=(LABEL_MAX)
                        placeholder="Who is it for?" aria-label="Recipient" autocomplete="off";
                    button type="submit" { "Get link" }
                }
                p ."hint" { "A label already used for this note gives back its existing link." }
                @if !links.is_empty() {
                    (link_list(state, links, None, marked))
                }
                a ."all" href="/links" { "All shared links" }
            }
        }
    }
}

/// Links as a list. `entries` names each link's page (on `/links`, where
/// the links are of many pages); `marked` highlights one.
fn link_list(
    state: &WebState,
    links: &[ShareRecord],
    entries: Option<&[Entry]>,
    marked: Option<&str>,
) -> Markup {
    let tz = time_zone(&state.timezone);
    let today = today(&state.timezone);
    let back = if entries.is_some() { "list" } else { "page" };
    html! {
        ul ."links" {
            @for link in links {
                @let url = link.url(&state.public_base_url);
                @let label = link.label.as_deref().unwrap_or("Unlabelled");
                li aria-current=[(marked == Some(link.id.as_str())).then_some("true")] {
                    div ."link-head" {
                        strong { (label) }
                        @if let Some(entries) = entries {
                            a href=(url_path_of(&link.path)) { (title_of(entries, &link.path)) }
                        }
                        span ."when" {
                            "Created " (day(link.created_at, &tz, today))
                            " · "
                            @match link.last_used_at {
                                Some(at) => { "opened " (day(at, &tz, today)) },
                                None => "never opened",
                            }
                        }
                    }
                    div ."link-row" {
                        input type="text" readonly value=(url) aria-label={ "Link for " (label) };
                        button type="button" data-copy=(url) hidden { "Copy" }
                        form method="post" action={ "/links/" (link.id) "/revoke" } data-confirm={ "Revoke the link for " (label) "?" } {
                            input type="hidden" name="back" value=(back);
                            button type="submit" { "Revoke" }
                        }
                    }
                }
            }
        }
    }
}

fn day(unix: i64, tz: &TimeZone, today: Date) -> Markup {
    let date = jiff::Timestamp::from_second(unix)
        .map_or(today, |t| t.to_zoned_datetime(tz.clone()).date());
    html! { time datetime=(date) { (relative_day(date, today)) } }
}

/// Whether a write came from one of our own pages. Browsers set
/// `Sec-Fetch-Site` on every request and no page can forge it; older ones
/// get the `Origin` header compared with `Host` instead. A request carrying
/// neither (a script, not a browser) is refused: the CLI and the MCP tools
/// are the ways to mint without one.
fn same_origin(headers: &HeaderMap) -> bool {
    if let Some(site) = headers.get("sec-fetch-site") {
        return site == "same-origin";
    }
    let (Some(origin), Some(host)) = (headers.get(ORIGIN), headers.get(HOST)) else {
        return false;
    };
    origin
        .to_str()
        .ok()
        .and_then(|o| o.split_once("://"))
        .is_some_and(|(_, authority)| authority.as_bytes() == host.as_bytes())
}

fn encode_path(path: &str) -> String {
    utf8_percent_encode(path, LOCATION).to_string()
}

fn redirect(location: &str) -> Response {
    Redirect::to(location).into_response()
}

fn forbidden() -> Response {
    (
        StatusCode::FORBIDDEN,
        [("content-type", "text/plain; charset=utf-8")],
        "Forbidden\n",
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(*name, HeaderValue::from_static(value));
        }
        map
    }

    #[test]
    fn same_origin_trusts_fetch_metadata_first() {
        assert!(same_origin(&headers(&[("sec-fetch-site", "same-origin")])));
        assert!(!same_origin(&headers(&[("sec-fetch-site", "cross-site")])));
        assert!(!same_origin(&headers(&[("sec-fetch-site", "same-site")])));
        // Fetch metadata wins over a matching Origin.
        assert!(!same_origin(&headers(&[
            ("sec-fetch-site", "cross-site"),
            ("origin", "https://kb.example.com"),
            ("host", "kb.example.com"),
        ])));
    }

    #[test]
    fn same_origin_falls_back_to_origin_against_host() {
        assert!(same_origin(&headers(&[
            ("origin", "https://kb.example.com"),
            ("host", "kb.example.com"),
        ])));
        assert!(!same_origin(&headers(&[
            ("origin", "https://evil.example"),
            ("host", "kb.example.com"),
        ])));
        assert!(!same_origin(&headers(&[
            ("origin", "null"),
            ("host", "kb.example.com")
        ])));
        assert!(!same_origin(&headers(&[])));
    }

    #[test]
    fn redirect_targets_are_valid_header_values() {
        assert_eq!(encode_path("/reference/a note"), "/reference/a%20note");
        assert_eq!(
            encode_path("/reference/заметка"),
            "/reference/%D0%B7%D0%B0%D0%BC%D0%B5%D1%82%D0%BA%D0%B0"
        );
        assert_eq!(encode_path("/odd/a?b#c"), "/odd/a%3Fb%23c");
    }
}
