//! Markdown → HTML for the two web tiers.
//!
//! Vault Markdown is CommonMark + GFM plus two Obsidian-isms comrak knows
//! nothing about: `[[wikilinks]]` and ```dataview blocks. Both are handled in
//! a pre-parse pass over the source, then comrak does the rest with raw HTML
//! escaped (`render.unsafe_` stays off), so note content can never inject
//! markup into the page.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::LazyLock;

use comrak::adapters::{SyntaxHighlightMeta, SyntaxHighlighterAdapter};
use comrak::nodes::{AstNode, NodeValue};
use regex::Regex;
use syntect::html::{ClassStyle, ClassedHTMLGenerator, css_for_theme_with_class_style};
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;
use two_face::theme::EmbeddedThemeName;

/// Which audience a page is rendered for. The tier decides what happens to
/// wikilinks: an owner navigates the vault, a recipient must not be able to
/// walk out of the one page they were sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    Owner,
    Share,
}

impl Tier {
    pub fn as_label(self) -> &'static str {
        match self {
            Tier::Owner => "owner",
            Tier::Share => "share",
        }
    }
}

/// Wikilink target → owner-tier URL. Keyed by both the full extension-less
/// vault path and the bare file stem, both lowercased, because notes link to
/// each other by name (`[[rust-book]]`) as often as by path.
pub type LinkMap = HashMap<String, String>;

/// Build a [`LinkMap`] from the index's vault paths. A stem claimed by two
/// notes resolves to the first in the supplied order; the full-path key is
/// always unambiguous.
pub fn link_map(vault_paths: &[String]) -> LinkMap {
    let mut map = LinkMap::new();
    for path in vault_paths {
        let url = url_path_of(path);
        let key = url.trim_start_matches('/').to_lowercase();
        if let Some(stem) = key.rsplit('/').next() {
            map.entry(stem.to_owned()).or_insert_with(|| url.clone());
        }
        map.insert(key, url);
    }
    map
}

/// Owner-tier URL for a vault path: `reference/books/rust-book.md` →
/// `/reference/books/rust-book`, `projects/big/index.md` → `/projects/big`.
pub fn url_path_of(vault_path: &str) -> String {
    let stripped = vault_path.strip_suffix(".md").unwrap_or(vault_path);
    let stripped = stripped.strip_suffix("/index").unwrap_or(stripped);
    format!("/{}", stripped.trim_start_matches('/'))
}

/// One heading of a rendered note, for the "On this page" outline. `id` is
/// the anchor comrak wrote on the heading element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heading {
    pub level: u8,
    pub id: String,
    pub text: String,
}

pub struct Rendered {
    pub html: String,
    /// Level 2 and 3 headings, in document order.
    pub outline: Vec<Heading>,
}

/// Markers wrapped around a link the share tier flattened, swapped for a
/// `<span class="xref">` once comrak has escaped everything else. Private-use
/// code points, stripped from the source first, so a note cannot forge one.
const XREF_OPEN: char = '\u{E000}';
const XREF_CLOSE: char = '\u{E001}';
const XREF_SPAN: &str = r#"<span class="xref" title="Not included in this share">"#;

pub fn markdown_to_html(source: &str, tier: Tier, links: &LinkMap) -> String {
    render(source, tier, links, "").html
}

/// Render a note. `base` is its vault path (`projects/big/index.md`), against
/// which relative Markdown links resolve on the owner tier; `""` leaves them
/// as written.
pub fn render(source: &str, tier: Tier, links: &LinkMap, base: &str) -> Rendered {
    let source = match tier {
        Tier::Share => Cow::Owned(source.replace([XREF_OPEN, XREF_CLOSE], "")),
        Tier::Owner => Cow::Borrowed(source),
    };
    let source = strip_dataview(&source);
    let source = rewrite_wikilinks(&source, tier, links);

    let mut options = comrak::Options::default();
    options.extension.table = true;
    options.extension.strikethrough = true;
    options.extension.tasklist = true;
    options.extension.autolink = true;
    options.extension.footnotes = true;
    options.extension.header_id_prefix = Some(String::new());
    options.render.tasklist_classes = true;
    // `render.unsafe_` stays at its default `false`: raw HTML in a note is
    // escaped rather than emitted, which is what keeps a shared page from
    // carrying script into a recipient's browser.

    let arena = comrak::Arena::new();
    let root = comrak::parse_document(&arena, &source, &options);
    match tier {
        Tier::Share => flatten_internal_links(&arena, root),
        Tier::Owner if !base.is_empty() => resolve_relative_links(root, base),
        Tier::Owner => {}
    }
    let outline = outline(root);

    let mut plugins = comrak::options::Plugins::default();
    plugins.render.codefence_syntax_highlighter = Some(&Highlighter);

    let mut out = String::new();
    comrak::format_html_with_plugins(root, &options, &mut out, &plugins)
        .expect("writing HTML into a String cannot fail");
    if tier == Tier::Share {
        out = out
            .replace(XREF_OPEN, XREF_SPAN)
            .replace(XREF_CLOSE, "</span>");
    }
    Rendered {
        html: decorate_tasks(&out),
        outline,
    }
}

/// A one-line snippet of Markdown (a task's text) as inline HTML, its
/// relative links resolved against `base`.
pub fn render_inline(source: &str, links: &LinkMap, base: &str) -> String {
    let html = render(source, Tier::Owner, links, base).html;
    let html = html.trim();
    html.strip_prefix("<p>")
        .and_then(|h| h.strip_suffix("</p>"))
        .unwrap_or(html)
        .to_owned()
}

/// Headings in document order, each with the id comrak's renderer gives it.
/// Every heading goes through the anchorizer, as it does in the renderer, so
/// duplicate titles get the same `-1` suffixes.
fn outline<'a>(root: &'a AstNode<'a>) -> Vec<Heading> {
    let mut anchorizer = comrak::Anchorizer::new();
    let mut headings = Vec::new();
    for node in root.descendants() {
        let level = match &node.data.borrow().value {
            NodeValue::Heading(h) => h.level,
            _ => continue,
        };
        let text = node.collect_text();
        let id = anchorizer.anchorize(&text);
        if (2..=3).contains(&level) {
            headings.push(Heading { level, id, text });
        }
    }
    headings
}

/// Owner tier: a relative link in a note (`[log](log.md)`) is relative to the
/// note's file, but the page's URL drops `.md` and `/index`, so a browser
/// would resolve it against the wrong directory. Rewrite each to the
/// absolute URL of its target.
fn resolve_relative_links<'a>(root: &'a AstNode<'a>, base: &str) {
    let dir = base.rsplit_once('/').map_or("", |(dir, _)| dir);
    for node in root.descendants() {
        if let NodeValue::Link(link) = &mut node.data.borrow_mut().value
            && !keeps_its_anchor(&link.url)
            && !link.url.starts_with('/')
        {
            link.url = resolve_against(dir, &link.url);
        }
    }
}

/// `dir` + relative `target` → an owner-tier URL. `..` past the vault root is
/// clamped at the root; the page route rejects anything that escapes anyway.
fn resolve_against(dir: &str, target: &str) -> String {
    let (path, fragment) = match target.split_once('#') {
        Some((path, fragment)) => (path, Some(fragment)),
        None => (target, None),
    };
    let mut parts: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    let joined = parts.join("/");
    let mut url = if joined.ends_with(".md") {
        url_path_of(&joined)
    } else {
        format!("/{joined}")
    };
    if let Some(fragment) = fragment {
        url.push('#');
        url.push_str(fragment);
    }
    url
}

/// Obsidian Tasks metadata on task lines — priority emoji, dates, recurrence,
/// `🆔` ids — turned into small labels, ids dropped. Runs on rendered HTML,
/// limited to each task item's own text, so the captured text is already
/// escaped.
fn decorate_tasks(html: &str) -> String {
    const ITEM: &str = r#"<li class="task-list-item">"#;
    if !html.contains(ITEM) {
        return html.to_owned();
    }
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find(ITEM) {
        let (before, after) = rest.split_at(start + ITEM.len());
        out.push_str(before);
        let end = ["</li>", "<ul", "<ol"]
            .iter()
            .filter_map(|m| after.find(m))
            .min()
            .unwrap_or(after.len());
        out.push_str(&decorate_task_text(&after[..end]));
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

static TASK_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s*🆔\s*[^\s<]+").expect("static pattern compiles"));
static TASK_DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(📅|⏳|🛫|✅)\s*(\d{4}-\d{2}-\d{2})").expect("static pattern compiles")
});
static TASK_RECURRENCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"🔁\s*([^<#📅⏳🛫✅🔺⏫🔼🔽⏬🆔]+)").expect("static pattern compiles")
});

fn decorate_task_text(text: &str) -> String {
    let text = TASK_ID.replace_all(text, "");
    let text = TASK_DATE.replace_all(&text, |caps: &regex::Captures<'_>| {
        let label = match &caps[1] {
            "📅" => "due",
            "⏳" => "scheduled",
            "🛫" => "starts",
            _ => "done",
        };
        format!(r#"<span class="meta-tag">{label} {}</span>"#, &caps[2])
    });
    let mut text = TASK_RECURRENCE
        .replace_all(&text, |caps: &regex::Captures<'_>| {
            format!(r#"<span class="meta-tag">↻ {}</span> "#, caps[1].trim())
        })
        .into_owned();
    for (emoji, class, label) in [
        ("🔺", "highest", "Highest"),
        ("⏫", "high", "High"),
        ("🔼", "medium", "Medium"),
        ("🔽", "low", "Low"),
        ("⏬", "lowest", "Lowest"),
    ] {
        text = text.replace(
            emoji,
            &format!(r#"<span class="prio prio-{class}">{label}</span>"#),
        );
    }
    text
}

/// bat's syntax set via two-face, so Nix, TOML and friends highlight too.
/// Deserialising it takes a while, hence once per process.
static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);

const CLASS_STYLE: ClassStyle = ClassStyle::SpacedPrefixed { prefix: "hl-" };

/// Fenced-code highlighter emitting classed spans, so colours live in
/// [`HIGHLIGHT_CSS`] and can follow the colour scheme. comrak's own
/// `SyntectAdapter` is not used: for an unknown language it sniffs the first
/// line and wraps the code in spans anyway, and when highlighting fails it
/// writes the code out unescaped.
struct Highlighter;

impl SyntaxHighlighterAdapter for Highlighter {
    fn write_highlighted(
        &self,
        output: &mut dyn fmt::Write,
        highlight: &SyntaxHighlightMeta<'_>,
    ) -> fmt::Result {
        let SyntaxHighlightMeta { lang, code, .. } = *highlight;
        // `find_syntax_by_token` matches file extension, then name, both
        // case-insensitively: `rs`, `Rust` and `rust` all land on Rust.
        let syntax = Some(lang)
            .filter(|l| !l.is_empty())
            .and_then(|l| SYNTAXES.find_syntax_by_token(l));
        if let Some(syntax) = syntax {
            let mut html =
                ClassedHTMLGenerator::new_with_class_style(syntax, &SYNTAXES, CLASS_STYLE);
            if LinesWithEndings::from(code).all(|line| {
                html.parse_html_for_line_which_includes_newline(line)
                    .is_ok()
            }) {
                return output.write_str(&html.finalize());
            }
        }
        comrak::html::escape(output, code)
    }

    fn write_pre_tag(
        &self,
        output: &mut dyn fmt::Write,
        _highlight: &SyntaxHighlightMeta<'_>,
        attributes: BTreeMap<&str, Cow<'_, str>>,
    ) -> fmt::Result {
        comrak::html::write_opening_tag(output, "pre", attributes)
    }

    fn write_code_tag(
        &self,
        output: &mut dyn fmt::Write,
        _highlight: &SyntaxHighlightMeta<'_>,
        attributes: BTreeMap<&str, Cow<'_, str>>,
    ) -> fmt::Result {
        comrak::html::write_opening_tag(output, "code", attributes)
    }
}

/// Token colours for [`Highlighter`]'s classes: the light theme unless the
/// OS prefers dark, with `data-theme` on `<html>` overriding the OS either
/// way. Each theme sits behind mutually exclusive conditions rather than
/// dark merely overriding light, because the two themes colour different
/// scope sets and a light-only rule would otherwise leak into dark mode.
/// Theme backgrounds are left out; `pre` keeps the page's own.
pub static HIGHLIGHT_CSS: LazyLock<String> = LazyLock::new(|| {
    let themes = two_face::theme::extra();
    let css = |name| {
        css_for_theme_with_class_style(themes.get(name), CLASS_STYLE)
            .expect("embedded theme renders to CSS")
            .lines()
            .map(str::trim)
            .filter(|l| !l.starts_with(['/', '*']) && !l.starts_with("background-color"))
            .collect::<String>()
    };
    let (light, dark) = (
        css(EmbeddedThemeName::OneHalfLight),
        css(EmbeddedThemeName::OneHalfDark),
    );
    format!(
        "@media (prefers-color-scheme: light) {{ :root:not([data-theme=dark]) {{ {light} }} }}\n\
         :root[data-theme=light] {{ {light} }}\n\
         @media (prefers-color-scheme: dark) {{ :root:not([data-theme=light]) {{ {dark} }} }}\n\
         :root[data-theme=dark] {{ {dark} }}\n"
    )
});

/// Share tier: unwrap every link and image whose destination points back into
/// the knowledge base, leaving the text behind between [`XREF_OPEN`] and
/// [`XREF_CLOSE`]. Flattening wikilinks is not enough on its own — an
/// ordinary `[note](/areas/health)` written by hand is the same door out of
/// the shared page. Destinations carrying a scheme (`https:`, `mailto:`) name
/// somebody else's site and are left alone.
fn flatten_internal_links<'a>(arena: &'a comrak::Arena<'a>, root: &'a AstNode<'a>) {
    // Collected first: the walk rewrites the tree it is iterating over.
    let nodes: Vec<&'a AstNode<'a>> = root.descendants().collect();
    for node in nodes {
        let internal = match &node.data.borrow().value {
            NodeValue::Link(link) | NodeValue::Image(link) => !keeps_its_anchor(&link.url),
            _ => false,
        };
        if !internal {
            continue;
        }
        let marker = |c: char| arena.alloc(AstNode::from(NodeValue::Text(c.to_string().into())));
        node.insert_before(marker(XREF_OPEN));
        for child in node.children().collect::<Vec<_>>() {
            node.insert_before(child);
        }
        node.insert_before(marker(XREF_CLOSE));
        node.detach();
    }
}

/// Destinations that stay clickable on the share tier: another site (the
/// destination carries a URL scheme or is protocol-relative) or an anchor
/// inside the page the recipient is already looking at.
fn keeps_its_anchor(url: &str) -> bool {
    if url.starts_with('#') || url.starts_with("//") {
        return true;
    }
    // A scheme is `ALPHA *( ALNUM / "+" / "-" / "." ) ":"` at the very start.
    match url.find(':') {
        Some(0) | None => false,
        Some(end) => {
            let scheme = &url[..end];
            scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        }
    }
}

/// Drop ```dataview fenced blocks. Evaluating them would mean reimplementing
/// a query engine; showing the query text would be noise.
fn strip_dataview(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut skipping: Option<String> = None;

    for line in source.lines() {
        match &skipping {
            Some(fence) => {
                if line.trim_end() == *fence || line.trim_start().starts_with(fence.as_str()) {
                    skipping = None;
                }
            }
            None => {
                if let Some(fence) = dataview_fence(line) {
                    skipping = Some(fence);
                } else {
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
    }
    out
}

/// The fence run (``` or ~~~) opening a fenced block and its lowercased info
/// string, if `line` opens one.
fn code_fence(line: &str) -> Option<(String, String)> {
    let trimmed = line.trim_start();
    let marker = trimmed.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let fence: String = trimmed.chars().take_while(|c| *c == marker).collect();
    if fence.len() < 3 {
        return None;
    }
    let info = trimmed[fence.len()..].trim().to_ascii_lowercase();
    Some((fence, info))
}

/// The fence string opening a dataview block, if `line` is one.
fn dataview_fence(line: &str) -> Option<String> {
    let (fence, info) = code_fence(line)?;
    (info == "dataview" || info.starts_with("dataview ")).then_some(fence)
}

// `[[target]]`, `[[target|alias]]`, `[[target#heading]]`, and the `![[embed]]`
// transclusion form. Brackets are excluded from the inner group so a nested
// `]` can't run the match past the intended close. The leading `!` is part of
// the match and is dropped: leaving it would turn the rewritten link into
// `![alias](/url)`, which CommonMark reads as an image tag pointing at an HTML
// page. An embed therefore renders as a link to its target, not inline.
static WIKILINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"!?\[\[([^\[\]]+)\]\]").expect("static wikilink pattern compiles")
});

/// Rewrite `[[wikilinks]]` into something CommonMark understands.
///
/// Owner tier: a Markdown link to the target page when the target resolves,
/// plain text when it does not (a dead link is worse than plain prose).
/// Share tier: always text, marked as a reference the recipient was not sent —
/// they must not be able to navigate from the shared note into the rest of
/// the KB.
///
/// ponytail: operates on the raw source, so a wikilink inside a fenced code
/// block is rewritten too. Move the pass into a comrak AST walk if a note
/// ever needs to show wikilink syntax literally.
fn rewrite_wikilinks(source: &str, tier: Tier, links: &LinkMap) -> String {
    WIKILINK
        .replace_all(source, |caps: &regex::Captures<'_>| {
            let inner = &caps[1];
            let (target, alias) = match inner.split_once('|') {
                Some((t, a)) => (t.trim(), a.trim()),
                None => (inner.trim(), inner.trim()),
            };
            // A `#heading` suffix names an anchor in the target note, not a
            // different note.
            let target = target.split('#').next().unwrap_or(target).trim();
            let text = escape_markdown_link_text(alias);

            match tier {
                Tier::Share => format!("{XREF_OPEN}{text}{XREF_CLOSE}"),
                Tier::Owner => match links.get(&target.to_lowercase()) {
                    // Angle-bracket destination: a vault filename may contain
                    // spaces or unbalanced parens, both of which stop a bare
                    // destination from parsing as a link at all.
                    Some(url) => format!(
                        "[{text}]({})",
                        comrak::escape_commonmark_link_destination(url)
                    ),
                    None => text,
                },
            }
        })
        .into_owned()
}

/// Backslash-escape the characters that would let link text terminate the
/// `[...]` it lands in.
fn escape_markdown_link_text(text: &str) -> String {
    text.replace('\\', r"\\")
        .replace('[', r"\[")
        .replace(']', r"\]")
}

/// First `# ` heading in the body, used as the page title when present.
/// Fenced blocks are skipped so a `# comment` in a shell snippet cannot
/// become the page title.
pub fn first_heading(body: &str) -> Option<String> {
    let mut open_fence: Option<String> = None;
    for line in body.lines() {
        match &open_fence {
            Some(fence) => {
                if line.trim_start().starts_with(fence.as_str()) {
                    open_fence = None;
                }
            }
            None => {
                if let Some((fence, _info)) = code_fence(line) {
                    open_fence = Some(fence);
                } else if let Some(heading) = line.strip_prefix("# ") {
                    let heading = heading.trim();
                    if !heading.is_empty() {
                        return Some(heading.to_owned());
                    }
                }
            }
        }
    }
    None
}

/// The body with its first `# ` heading line removed, for pages that draw
/// the title themselves. Same fence rules as [`first_heading`].
pub fn without_first_heading(body: &str) -> Cow<'_, str> {
    let mut open_fence: Option<String> = None;
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        match &open_fence {
            Some(fence) => {
                if line.trim_start().starts_with(fence.as_str()) {
                    open_fence = None;
                }
            }
            None => {
                if let Some((fence, _info)) = code_fence(line) {
                    open_fence = Some(fence);
                } else if line
                    .strip_prefix("# ")
                    .is_some_and(|h| !h.trim().is_empty())
                {
                    let mut out = String::with_capacity(body.len());
                    out.push_str(&body[..offset]);
                    out.push_str(&body[offset + line.len()..]);
                    return Cow::Owned(out);
                }
            }
        }
        offset += line.len();
    }
    Cow::Borrowed(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map() -> LinkMap {
        link_map(&[
            "reference/books/rust-book.md".to_owned(),
            "projects/big/index.md".to_owned(),
        ])
    }

    #[test]
    fn url_path_strips_extension_and_index() {
        assert_eq!(url_path_of("areas/health.md"), "/areas/health");
        assert_eq!(url_path_of("projects/big/index.md"), "/projects/big");
    }

    #[test]
    fn owner_wikilinks_become_links() {
        let html = markdown_to_html("See [[rust-book]].", Tier::Owner, &map());
        assert!(
            html.contains(r#"<a href="/reference/books/rust-book">rust-book</a>"#),
            "{html}"
        );
    }

    #[test]
    fn owner_wikilinks_resolve_by_full_path_alias_and_anchor() {
        let html = markdown_to_html(
            "[[reference/books/rust-book|The Book]] and [[rust-book#Chapter 1]]",
            Tier::Owner,
            &map(),
        );
        assert!(
            html.contains(r#"href="/reference/books/rust-book">The Book<"#),
            "{html}"
        );
        assert!(html.contains(r#">rust-book#Chapter 1<"#), "{html}");
    }

    #[test]
    fn unresolvable_owner_wikilink_degrades_to_text() {
        let html = markdown_to_html("[[no-such-note]]", Tier::Owner, &map());
        assert!(!html.contains("<a "), "{html}");
        assert!(html.contains("no-such-note"), "{html}");
    }

    #[test]
    fn embeds_never_become_image_tags() {
        // `![[x]]` rewritten naively yields `![alias](/url)` — an <img> whose
        // source is an HTML page.
        let owner = markdown_to_html("![[rust-book]]", Tier::Owner, &map());
        assert!(!owner.contains("<img"), "{owner}");
        assert!(
            owner.contains(r#"<a href="/reference/books/rust-book">rust-book</a>"#),
            "{owner}"
        );
        assert!(!owner.contains("!<a"), "stray bang: {owner}");

        let share = markdown_to_html("![[rust-book]]", Tier::Share, &map());
        assert!(!share.contains("<img") && !share.contains("<a "), "{share}");
        assert!(!share.contains('!'), "stray bang: {share}");
    }

    #[test]
    fn wikilink_targets_with_spaces_still_link() {
        let links = link_map(&["reference/my note (draft).md".to_owned()]);
        let html = markdown_to_html("[[my note (draft)]]", Tier::Owner, &links);
        assert!(
            html.contains(r#"href="/reference/my%20note%20(draft)""#),
            "{html}"
        );
    }

    #[test]
    fn share_wikilinks_are_plain_text() {
        let html = markdown_to_html("See [[rust-book]].", Tier::Share, &map());
        assert!(!html.contains("<a "), "{html}");
        assert!(html.contains("rust-book"), "{html}");
    }

    #[test]
    fn share_flattens_kb_links_but_keeps_outbound_ones() {
        let src = "[in](/areas/health) [rel](../areas/health) \
                   [out](https://example.com/) [anchor](#section) ![pic](img.png)";
        let html = markdown_to_html(src, Tier::Share, &map());
        assert!(!html.contains("/areas/health"), "kb link survived: {html}");
        assert!(html.contains("in") && html.contains("rel"), "{html}");
        assert!(html.contains(r#"href="https://example.com/""#), "{html}");
        assert!(html.contains(r##"href="#section""##), "{html}");
        assert!(!html.contains("<img"), "internal image survived: {html}");

        // The owner tier leaves every one of them alone.
        let owner = markdown_to_html(src, Tier::Owner, &map());
        assert!(owner.contains(r#"href="/areas/health""#), "{owner}");
        assert!(owner.contains("<img"), "{owner}");
    }

    #[test]
    fn dataview_blocks_are_dropped() {
        let src = "before\n\n```dataview\nLIST FROM #rust\n```\n\nafter\n";
        let html = markdown_to_html(src, Tier::Owner, &map());
        assert!(!html.contains("LIST FROM"), "{html}");
        assert!(html.contains("before") && html.contains("after"), "{html}");
    }

    #[test]
    fn known_languages_highlight_into_classed_spans() {
        let src = "```rust\nfn main() {}\n```\n";
        let html = markdown_to_html(src, Tier::Owner, &map());
        assert!(html.contains(r#"<code class="language-rust">"#), "{html}");
        assert!(html.contains(r#"<span class="hl-"#), "{html}");
        assert!(!html.contains("style="), "colours belong in CSS: {html}");
    }

    #[test]
    fn languages_the_vault_uses_resolve() {
        for lang in [
            "nix", "toml", "yaml", "rust", "python", "bash", "sh", "json", "Python",
        ] {
            assert!(SYNTAXES.find_syntax_by_token(lang).is_some(), "{lang}");
        }
    }

    #[test]
    fn unknown_or_missing_language_stays_plain() {
        for src in ["```nonsense\nx < y\n```\n", "```\nx < y\n```\n"] {
            let html = markdown_to_html(src, Tier::Owner, &map());
            assert!(!html.contains("hl-"), "{html}");
            assert!(html.contains("x &lt; y"), "{html}");
        }
    }

    /// Share pages are public, so highlighted code must stay escaped text.
    #[test]
    fn markup_inside_highlighted_code_is_escaped() {
        let src = "```html\n<script>alert(1)</script>\n```\n";
        let html = markdown_to_html(src, Tier::Share, &map());
        assert!(html.contains(r#"<code class="language-html">"#), "{html}");
        assert!(!html.contains("<script>"), "{html}");
        assert!(html.contains("&lt;"), "{html}");
    }

    #[test]
    fn tasks_render_as_checkboxes_with_dates() {
        let src = "- [ ] Implement the parser 📅 2026-06-01\n- [x] Set up the project\n";
        let html = markdown_to_html(src, Tier::Owner, &map());
        assert!(html.contains(r#"type="checkbox""#), "{html}");
        assert!(html.contains("disabled"), "{html}");
        assert!(html.contains("2026-06-01"), "{html}");
    }

    #[test]
    fn raw_html_in_a_note_is_escaped_not_emitted() {
        let html = markdown_to_html("<script>alert(1)</script>", Tier::Share, &map());
        assert!(!html.contains("<script>"), "{html}");
    }

    #[test]
    fn tables_render() {
        let src = "| a | b |\n| - | - |\n| 1 | 2 |\n";
        let html = markdown_to_html(src, Tier::Owner, &map());
        assert!(html.contains("<table>"), "{html}");
    }

    #[test]
    fn relative_links_resolve_against_the_note_not_the_url() {
        let src = "[log](log.md) [up](../other/x.md#part) [same](#here) [abs](/areas/health) [off](https://e.org/)";
        let html = render(src, Tier::Owner, &map(), "projects/big/index.md").html;
        assert!(html.contains(r#"href="/projects/big/log""#), "{html}");
        assert!(html.contains(r#"href="/projects/other/x#part""#), "{html}");
        assert!(html.contains(r##"href="#here""##), "{html}");
        assert!(html.contains(r#"href="/areas/health""#), "{html}");
        assert!(html.contains(r#"href="https://e.org/""#), "{html}");
        // `..` cannot climb out of the vault.
        assert_eq!(resolve_against("a", "../../../etc/passwd"), "/etc/passwd");
    }

    #[test]
    fn task_metadata_becomes_labels_and_ids_disappear() {
        let src = "- [ ] Ship it ⏫ 🔁 every week 📅 2026-06-01 🆔 abc123\n- [x] Done ✅ 2026-05-15\n\nPlain 🆔 kept\n";
        let html = markdown_to_html(src, Tier::Owner, &map());
        assert!(
            html.contains(r#"<span class="prio prio-high">High</span>"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<span class="meta-tag">↻ every week</span>"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<span class="meta-tag">due 2026-06-01</span>"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<span class="meta-tag">done 2026-05-15</span>"#),
            "{html}"
        );
        assert!(!html.contains("abc123"), "{html}");
        // Only task lines are touched.
        assert!(html.contains("Plain 🆔 kept"), "{html}");
    }

    #[test]
    fn share_marks_flattened_links_as_references() {
        let html = markdown_to_html(
            "See [[rust-book]] and [h](/areas/health).",
            Tier::Share,
            &map(),
        );
        assert!(
            html.contains(
                r#"<span class="xref" title="Not included in this share">rust-book</span>"#
            ),
            "{html}"
        );
        assert!(
            html.contains(r#"<span class="xref" title="Not included in this share">h</span>"#),
            "{html}"
        );
        // A note cannot forge the markers.
        let forged = markdown_to_html("\u{E000}<b>x\u{E001}", Tier::Share, &map());
        assert!(!forged.contains("xref"), "{forged}");
    }

    #[test]
    fn outline_lists_second_and_third_level_headings_with_their_ids() {
        let src = "# Title\n\n## Goal\n\n### Detail\n\n#### Deep\n\n## Goal\n";
        let rendered = render(src, Tier::Owner, &map(), "");
        let ids: Vec<(u8, &str)> = rendered
            .outline
            .iter()
            .map(|h| (h.level, h.id.as_str()))
            .collect();
        assert_eq!(ids, [(2, "goal"), (3, "detail"), (2, "goal-1")]);
        for (_, id) in ids {
            assert!(
                rendered.html.contains(&format!(r#"id="{id}""#)),
                "{}",
                rendered.html
            );
        }
    }

    #[test]
    fn without_first_heading_drops_only_the_title_line() {
        assert_eq!(
            without_first_heading("```sh\n# c\n```\n# Title\n\n## Sub\n"),
            "```sh\n# c\n```\n\n## Sub\n"
        );
        assert_eq!(without_first_heading("no title"), "no title");
    }

    #[test]
    fn first_heading_is_the_title() {
        assert_eq!(
            first_heading("---\n---\n\n# The Rust Book\n\nbody"),
            Some("The Rust Book".to_owned())
        );
        assert_eq!(first_heading("no heading here"), None);
    }

    #[test]
    fn first_heading_ignores_comments_in_fenced_blocks() {
        let body = "```sh\n# not a title\n```\n\n# The real one\n";
        assert_eq!(first_heading(body), Some("The real one".to_owned()));
    }
}
