//! Markdown → HTML for the two web tiers.
//!
//! Vault Markdown is CommonMark + GFM plus two Obsidian-isms comrak knows
//! nothing about: `[[wikilinks]]` and ```dataview blocks. Both are handled in
//! a pre-parse pass over the source, then comrak does the rest with raw HTML
//! escaped (`render.unsafe_` stays off), so note content can never inject
//! markup into the page.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::sync::LazyLock;

use comrak::adapters::SyntaxHighlighterAdapter;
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

pub fn markdown_to_html(source: &str, tier: Tier, links: &LinkMap) -> String {
    let source = strip_dataview(source);
    let source = rewrite_wikilinks(&source, tier, links);

    let mut options = comrak::Options::default();
    options.extension.table = true;
    options.extension.strikethrough = true;
    options.extension.tasklist = true;
    options.extension.autolink = true;
    options.extension.footnotes = true;
    // `render.unsafe_` stays at its default `false`: raw HTML in a note is
    // escaped rather than emitted, which is what keeps a shared page from
    // carrying script into a recipient's browser.

    let arena = comrak::Arena::new();
    let root = comrak::parse_document(&arena, &source, &options);
    if tier == Tier::Share {
        flatten_internal_links(root);
    }

    let mut plugins = comrak::options::Plugins::default();
    plugins.render.codefence_syntax_highlighter = Some(&Highlighter);

    let mut out = String::new();
    comrak::format_html_with_plugins(root, &options, &mut out, &plugins)
        .expect("writing HTML into a String cannot fail");
    out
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
        lang: Option<&str>,
        code: &str,
    ) -> fmt::Result {
        // `find_syntax_by_token` matches file extension, then name, both
        // case-insensitively: `rs`, `Rust` and `rust` all land on Rust.
        let syntax = lang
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
        attributes: HashMap<&'static str, Cow<'_, str>>,
    ) -> fmt::Result {
        comrak::html::write_opening_tag(output, "pre", attributes)
    }

    fn write_code_tag(
        &self,
        output: &mut dyn fmt::Write,
        attributes: HashMap<&'static str, Cow<'_, str>>,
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
/// the knowledge base, leaving the text behind. Flattening wikilinks is not
/// enough on its own — an ordinary `[note](/areas/health)` written by hand is
/// the same door out of the shared page. Destinations carrying a scheme
/// (`https:`, `mailto:`) name somebody else's site and are left alone.
fn flatten_internal_links<'a>(root: &'a AstNode<'a>) {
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
        for child in node.children().collect::<Vec<_>>() {
            node.insert_before(child);
        }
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
/// Share tier: always plain text — a recipient must not be able to navigate
/// from the shared note into the rest of the KB.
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
                Tier::Share => text,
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
