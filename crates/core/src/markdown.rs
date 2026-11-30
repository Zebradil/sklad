//! One pass over the markdown body: sections, links and checkbox items.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::LazyLock;

use pulldown_cmark::{Event, LinkType, Options, Parser, Tag, TagEnd, TextMergeWithOffset};
use regex::Regex;

use crate::link::{Link, LinkKind, kind_of};

/// A heading and everything up to the next heading of any level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    /// Heading texts from the outermost enclosing heading down to this
    /// section's own. Empty only for the content before the first heading.
    pub trail: Vec<String>,
    /// 1–6, or 0 for the content before the first heading.
    pub level: u8,
    /// GitHub-style slug, unique within the document (`x`, `x-1`, …).
    /// `None` for the content before the first heading.
    pub anchor: Option<String>,
    /// Byte range into `Document::raw`, from the start of the heading line
    /// to the start of the next heading line.
    pub bytes: Range<usize>,
    /// 1-based, inclusive, in file coordinates.
    pub line_start: usize,
    pub line_end: usize,
    /// The content below the heading as plain text, for indexing.
    pub blocks: Vec<Block>,
}

impl Section {
    /// The blocks' text, one block per line.
    pub fn plain(&self) -> String {
        let texts: Vec<&str> = self.blocks.iter().map(|b| b.plain.as_str()).collect();
        texts.join("\n")
    }
}

/// The plain text of one leaf block (paragraph, list item, code block,
/// table row, …): link text kept; link targets, URLs and HTML dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    /// 1-based, inclusive, in file coordinates. Line `i` of `plain` comes
    /// from source line `line_start + i`.
    pub line_start: usize,
    pub line_end: usize,
    pub plain: String,
}

/// A GFM task list item: `- [?] text`, with any bullet or ordered marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkbox {
    /// The character between the brackets, as written: `' '`, `'x'`, `'-'`, …
    pub marker: char,
    /// The rest of the item's first line, trimmed.
    pub text: String,
    /// 1-based, in file coordinates.
    pub line: usize,
    /// List nesting: 0 for a top-level item.
    pub depth: usize,
    /// Index into `Document::sections`.
    pub section: usize,
}

pub(crate) struct Body {
    pub sections: Vec<Section>,
    pub links: Vec<Link>,
    pub checkboxes: Vec<Checkbox>,
    pub h1: Option<String>,
}

const OPTIONS: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_TASKLISTS)
    .union(Options::ENABLE_FOOTNOTES)
    .union(Options::ENABLE_WIKILINKS);

/// Bare URLs in text. Trailing punctuation is trimmed by `trim_url`.
static URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"https?://[^\s<>]+").expect("static pattern compiles"));

/// Parses the markdown in `raw[body_start..]`. Offsets and lines in the
/// result are in `raw` coordinates.
pub(crate) fn parse(raw: &str, body_start: usize) -> Body {
    let mut p = Pass {
        raw,
        newlines: raw.match_indices('\n').map(|(i, _)| i).collect(),
        drafts: vec![Draft::new(body_start, 0)],
        links: Vec::new(),
        checkboxes: Vec::new(),
        stack: Vec::new(),
        anchors: HashSet::new(),
        next_suffix: HashMap::new(),
        h1: None,
        heading: None,
        open: Vec::new(),
        hide_text: false,
        code_block: false,
        list_depth: 0,
    };
    let events =
        TextMergeWithOffset::new(Parser::new_ext(&raw[body_start..], OPTIONS).into_offset_iter());
    for (event, range) in events {
        p.event(event, body_start + range.start..body_start + range.end);
    }
    p.finish()
}

struct Draft {
    start: usize,
    level: u8,
    trail: Vec<String>,
    anchor: Option<String>,
    blocks: Vec<Block>,
    /// The block being read: the first and last source line of its text,
    /// and the text. Line `first + i` holds the text's line `i`.
    current: Option<(usize, usize, String)>,
}

impl Draft {
    fn new(start: usize, level: u8) -> Self {
        Self {
            start,
            level,
            trail: Vec::new(),
            anchor: None,
            blocks: Vec::new(),
            current: None,
        }
    }
}

struct Pass<'a> {
    raw: &'a str,
    newlines: Vec<usize>,
    drafts: Vec<Draft>,
    links: Vec<Link>,
    checkboxes: Vec<Checkbox>,
    /// Enclosing headings of the current position: (level, text).
    stack: Vec<(u8, String)>,
    anchors: HashSet<String>,
    /// Slug → the next suffix to try, so repeated headings stay linear.
    next_suffix: HashMap<String, usize>,
    h1: Option<String>,
    /// Text of the heading being read; heading text stays out of blocks.
    heading: Option<String>,
    /// Indices into `links` of the links and images being read. An image
    /// can sit inside a link.
    open: Vec<usize>,
    /// Inside `[[target]]` without an alias, whose plain text was already
    /// written as the target's name.
    hide_text: bool,
    code_block: bool,
    list_depth: usize,
}

impl Pass<'_> {
    fn line(&self, offset: usize) -> usize {
        self.newlines.partition_point(|&n| n < offset) + 1
    }

    fn section(&self) -> usize {
        self.drafts.len() - 1
    }

    fn writes_plain(&self) -> bool {
        self.heading.is_none() && !self.hide_text
    }

    /// Appends text that came from `span` to the current block. The block's
    /// lines leave out whitespace-only lines at either end of `text`, such
    /// as blank lines at the edges of a code block.
    ///
    /// Lines are counted, not bytes: container prefixes (`> `, list
    /// indentation) sit in the source but not in `text`. Source lines the
    /// text skips (inside multi-line inline HTML or code spans) become line
    /// breaks in the block's text, so its line `i` stays at `first + i`.
    fn push_plain(&mut self, text: &str, span: Range<usize>) {
        if !self.writes_plain() {
            return;
        }
        let at = self.line(span.start);
        let after = self.line(span.end);
        let Some(draft) = self.drafts.last_mut() else {
            return;
        };
        if text.trim().is_empty() {
            if let Some((_, _, plain)) = &mut draft.current {
                plain.push_str(text);
            }
            return;
        }
        let rest = text.trim_start();
        let first = at + text[..text.len() - rest.len()].matches('\n').count();
        let trailing = text[text.trim_end().len()..].matches('\n').count();
        // Saturating: an entity like `&#10;` is a newline in `text` only.
        let last = after.saturating_sub(trailing);
        match &mut draft.current {
            Some((start, end, plain)) => {
                let reached = *start + plain.matches('\n').count();
                plain.extend(std::iter::repeat_n('\n', at.saturating_sub(reached)));
                plain.push_str(text);
                *end = (*end).max(last);
            }
            None => draft.current = Some((first, last.max(first), rest.to_owned())),
        }
    }

    /// Appends a separator to the current block, if one is open.
    fn push_separator(&mut self, separator: char) {
        if !self.writes_plain() {
            return;
        }
        if let Some((_, _, plain)) = self.drafts.last_mut().and_then(|d| d.current.as_mut()) {
            plain.push(separator);
        }
    }

    /// Closes the current block at a block boundary.
    fn flush(&mut self) {
        let Some((line_start, line_end, plain)) =
            self.drafts.last_mut().and_then(|d| d.current.take())
        else {
            return;
        };
        let plain = plain.trim().replace('\r', "");
        if plain.is_empty() {
            return;
        }
        let block = Block {
            line_start,
            line_end,
            plain,
        };
        if let Some(draft) = self.drafts.last_mut() {
            draft.blocks.push(block);
        }
    }

    fn event(&mut self, event: Event<'_>, range: Range<usize>) {
        let at = range.start;
        let embed = matches!(event, Event::Start(Tag::Image { .. }));
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                self.flush();
                let line_start = self.raw[..at].rfind('\n').map_or(0, |i| i + 1);
                let body_start = self.drafts[0].start;
                self.drafts
                    .push(Draft::new(line_start.max(body_start), level as u8));
                self.heading = Some(String::new());
            }
            Event::End(TagEnd::Heading(level)) => self.end_heading(level as u8),
            Event::Start(
                Tag::Link {
                    link_type,
                    dest_url,
                    ..
                }
                | Tag::Image {
                    link_type,
                    dest_url,
                    ..
                },
            ) => {
                let kind = match link_type {
                    LinkType::WikiLink { .. } => LinkKind::Wiki,
                    LinkType::Autolink | LinkType::Email => LinkKind::External,
                    _ => kind_of(&dest_url),
                };
                let mut link =
                    Link::new(kind, dest_url.into_string(), self.line(at), self.section());
                link.embed = embed;
                if link_type == (LinkType::WikiLink { has_pothole: false }) {
                    let name = wiki_name(&link);
                    self.push_plain(&name, range);
                    self.hide_text = true;
                }
                self.open.push(self.links.len());
                self.links.push(link);
            }
            Event::End(TagEnd::Link | TagEnd::Image) => {
                self.hide_text = false;
                if let Some(i) = self.open.pop() {
                    let text = self.links[i].text.trim().to_owned();
                    self.links[i].text = text;
                }
            }
            Event::Text(text) => self.text(&text, range, false),
            Event::Code(text) => self.text(&text, range, true),
            Event::SoftBreak | Event::HardBreak => {
                if let Some(h) = &mut self.heading {
                    h.push(' ');
                }
                for &i in &self.open {
                    self.links[i].text.push(' ');
                }
                self.push_separator('\n');
            }
            Event::Start(Tag::Item) => {
                self.flush();
                // A nested item after a tab can start at the line break
                // before it, where indentation only partly consumed the tab.
                let rest = &self.raw[at..];
                let at = at + rest.len() - rest.trim_start_matches([' ', '\t', '\r', '\n']).len();
                if let Some((marker, text)) = checkbox(&self.raw[at..]) {
                    self.checkboxes.push(Checkbox {
                        marker,
                        text: text.to_owned(),
                        line: self.line(at),
                        depth: self.list_depth.saturating_sub(1),
                        section: self.section(),
                    });
                }
            }
            Event::Start(Tag::List(_)) => {
                self.list_depth += 1;
                self.flush();
            }
            Event::End(TagEnd::List(_)) => {
                self.list_depth = self.list_depth.saturating_sub(1);
                self.flush();
            }
            Event::Start(Tag::CodeBlock(_)) => {
                self.flush();
                self.code_block = true;
            }
            Event::End(TagEnd::CodeBlock) => {
                self.flush();
                self.code_block = false;
            }
            Event::End(TagEnd::TableCell) => self.push_separator(' '),
            Event::Start(
                Tag::Paragraph
                | Tag::BlockQuote(_)
                | Tag::TableRow
                | Tag::TableHead
                | Tag::HtmlBlock
                | Tag::FootnoteDefinition(_),
            )
            | Event::End(
                TagEnd::Paragraph
                | TagEnd::Item
                | TagEnd::BlockQuote(_)
                | TagEnd::TableRow
                | TagEnd::TableHead
                | TagEnd::HtmlBlock
                | TagEnd::FootnoteDefinition,
            )
            | Event::Rule => self.flush(),
            _ => {}
        }
    }

    fn end_heading(&mut self, level: u8) {
        let text = self.heading.take().unwrap_or_default().trim().to_owned();
        while self.stack.last().is_some_and(|(l, _)| *l >= level) {
            self.stack.pop();
        }
        self.stack.push((level, text.clone()));

        // Same scheme as comrak: a literal `Setup-1` heading can take a
        // suffixed slug, so the set of used slugs is checked too.
        let base = slug(&text);
        let mut n = self.next_suffix.get(&base).copied().unwrap_or(0);
        let anchor = loop {
            let candidate = if n == 0 {
                base.clone()
            } else {
                format!("{base}-{n}")
            };
            if !self.anchors.contains(&candidate) {
                break candidate;
            }
            n += 1;
        };
        self.next_suffix.insert(base, n + 1);
        self.anchors.insert(anchor.clone());

        let trail = self.stack.iter().map(|(_, t)| t.clone()).collect();
        if let Some(draft) = self.drafts.last_mut() {
            draft.trail = trail;
            draft.anchor = Some(anchor);
        }
        if level == 1 && self.h1.is_none() && !text.is_empty() {
            self.h1 = Some(text);
        }
    }

    fn text(&mut self, text: &str, span: Range<usize>, code: bool) {
        if let Some(h) = &mut self.heading {
            h.push_str(text);
        }
        for &i in &self.open {
            self.links[i].text.push_str(text);
        }
        if code || self.code_block {
            self.push_plain(text, span);
            return;
        }
        let mut kept = String::with_capacity(text.len());
        let mut last = 0;
        for m in URL.find_iter(text) {
            let url = trim_url(m.as_str());
            kept.push_str(&text[last..m.start()]);
            last = m.start() + url.len();
            if self.open.is_empty() {
                let mut link = Link::new(
                    LinkKind::External,
                    url.to_owned(),
                    self.line(span.start),
                    self.section(),
                );
                link.text = url.to_owned();
                self.links.push(link);
            }
        }
        kept.push_str(&text[last..]);
        self.push_plain(&kept, span);
    }

    fn finish(mut self) -> Body {
        self.flush();
        let Pass {
            raw,
            newlines,
            mut drafts,
            mut links,
            mut checkboxes,
            h1,
            ..
        } = self;
        // Content before the first heading is a section only when it holds
        // something, or when there is no heading at all.
        if drafts.len() > 1 && raw[drafts[0].start..drafts[1].start].trim().is_empty() {
            drafts.remove(0);
            links
                .iter_mut()
                .for_each(|l| l.section = l.section.saturating_sub(1));
            checkboxes
                .iter_mut()
                .for_each(|c| c.section = c.section.saturating_sub(1));
        }
        let line = |offset: usize| newlines.partition_point(|&n| n < offset) + 1;
        let ends: Vec<usize> = drafts
            .iter()
            .skip(1)
            .map(|d| d.start)
            .chain([raw.len()])
            .collect();
        let sections = drafts
            .into_iter()
            .zip(ends)
            .map(|(d, end)| Section {
                line_start: line(d.start),
                line_end: if end > d.start {
                    line(end - 1)
                } else {
                    line(d.start)
                },
                bytes: d.start..end,
                trail: d.trail,
                level: d.level,
                anchor: d.anchor,
                blocks: d.blocks,
            })
            .collect();
        Body {
            sections,
            links,
            checkboxes,
            h1,
        }
    }
}

/// GitHub's heading slug, as comrak computes it: lowercase, keep letters,
/// marks, numbers, connector punctuation, spaces and `-`, then spaces to `-`.
pub(crate) fn slug(text: &str) -> String {
    static REJECTED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"[^\p{L}\p{M}\p{N}\p{Pc} -]").expect("static pattern compiles")
    });
    REJECTED
        .replace_all(&text.to_lowercase(), "")
        .replace(' ', "-")
}

/// Plan 13 section 3: `[[a/b-c#x]]` reads as `b c` in plain text.
fn wiki_name(link: &Link) -> String {
    let target = link.raw.split('#').next().unwrap_or_default().trim();
    let stem = target.rsplit('/').next().unwrap_or(target);
    let stem = stem.strip_suffix(".md").unwrap_or(stem);
    if stem.is_empty() {
        link.anchor.clone().unwrap_or_default()
    } else {
        stem.replace('-', " ")
    }
}

/// GFM-style trimming: trailing punctuation, and a `)` with no partner.
fn trim_url(mut url: &str) -> &str {
    loop {
        url = url.trim_end_matches(['.', ',', ':', ';', '!', '?', '\'', '"', '*', '_', '~']);
        if url.ends_with(')') && url.matches(')').count() > url.matches('(').count() {
            url = &url[..url.len() - 1];
        } else {
            return url;
        }
    }
}

/// Reads `[?]` after a list marker at the start of `item`. The marker may be
/// any single character, so `[-]` and `[/]` count; it must be followed by
/// whitespace or the end of the line.
fn checkbox(item: &str) -> Option<(char, &str)> {
    // Callers skip the whitespace before the list marker.
    let item = item.trim_start_matches([' ', '\t']);
    let rest = match item.strip_prefix(['-', '*', '+']) {
        Some(rest) => rest,
        None => {
            let digits = item.trim_start_matches(|c: char| c.is_ascii_digit());
            if digits.len() == item.len() {
                return None;
            }
            digits.strip_prefix(['.', ')'])?
        }
    };
    let body = rest.trim_start_matches([' ', '\t']);
    if body.len() == rest.len() {
        return None;
    }
    let mut chars = body.chars();
    if chars.next()? != '[' {
        return None;
    }
    let marker = chars.next().filter(|c| !matches!(c, ']' | '\n' | '\r'))?;
    if chars.next()? != ']' {
        return None;
    }
    let line = chars.as_str().lines().next().unwrap_or_default();
    (line.is_empty() || line.starts_with([' ', '\t'])).then(|| (marker, line.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(src: &str) -> Body {
        parse(src, 0)
    }

    fn trails(b: &Body) -> Vec<Vec<&str>> {
        b.sections
            .iter()
            .map(|s| s.trail.iter().map(String::as_str).collect())
            .collect()
    }

    #[test]
    fn splits_sections_with_trails_levels_and_lines() {
        let src = "intro\n\n# Title\n\ntext\n\n## A\n\na body\n\n### A1\n\n## B\n\nb body\n";
        let b = body(src);
        assert_eq!(
            trails(&b),
            vec![
                vec![],
                vec!["Title"],
                vec!["Title", "A"],
                vec!["Title", "A", "A1"],
                vec!["Title", "B"],
            ]
        );
        let levels: Vec<u8> = b.sections.iter().map(|s| s.level).collect();
        assert_eq!(levels, [0, 1, 2, 3, 2]);
        let lines: Vec<(usize, usize)> = b
            .sections
            .iter()
            .map(|s| (s.line_start, s.line_end))
            .collect();
        assert_eq!(lines, [(1, 2), (3, 6), (7, 10), (11, 12), (13, 15)]);
        assert_eq!(&src[b.sections[2].bytes.clone()], "## A\n\na body\n\n");
        assert_eq!(b.sections[0].plain(), "intro");
        assert_eq!(b.sections[2].plain(), "a body");
        assert_eq!(b.sections[3].plain(), "");
        assert_eq!(b.h1.as_deref(), Some("Title"));
    }

    #[test]
    fn blank_preamble_is_dropped_and_lone_text_is_one_section() {
        let b = body("\n\n# T\n[x](y.md)\n");
        assert_eq!(b.sections.len(), 1);
        assert_eq!(b.sections[0].line_start, 3);
        assert_eq!(b.links[0].section, 0);

        let b = body("just text, no heading\n");
        assert_eq!(b.sections.len(), 1);
        assert_eq!(b.sections[0].anchor, None);
        assert_eq!(body("").sections.len(), 1);
    }

    #[test]
    fn headings_in_code_blocks_are_not_sections() {
        let b = body("# T\n\n```sh\n# not a heading\n```\n\n    # indented code\n");
        assert_eq!(b.sections.len(), 1);
        assert!(b.sections[0].plain().contains("# not a heading"));
    }

    #[test]
    fn duplicate_heading_slugs_get_suffixes() {
        let b = body(
            "# Notes\n## Setup\n## Setup\n## Setup-1\n## Setup\n## C++ & Rust_2 `fn()`!\n## Ünïcode Straße\n",
        );
        let anchors: Vec<&str> = b
            .sections
            .iter()
            .filter_map(|s| s.anchor.as_deref())
            .collect();
        assert_eq!(
            anchors,
            [
                "notes",
                "setup",
                "setup-1",
                "setup-1-1",
                "setup-2",
                "c--rust_2-fn",
                "ünïcode-straße"
            ]
        );
    }

    #[test]
    fn setext_and_crlf_headings() {
        let src = "Title\r\n=====\r\n\r\nbody line\r\n\r\n## Next ##\r\nmore\r\n";
        let b = body(src);
        assert_eq!(trails(&b), vec![vec!["Title"], vec!["Title", "Next"]]);
        assert_eq!(b.sections[0].plain(), "body line");
        assert_eq!((b.sections[1].line_start, b.sections[1].line_end), (6, 7));
        assert_eq!(b.sections[1].anchor.as_deref(), Some("next"));
    }

    #[test]
    fn extracts_every_link_kind() {
        let src = "# T\n\nSee [a](/notes/a.md), [b](../b.md#Part%202), [c][ref], [[w/one]], \
                   [[two#Sec|Two]], <https://example.com/auto>, and https://example.com/bare.\n\n\
                   [ref]: c.md\n";
        let b = body(src);
        let got: Vec<(LinkKind, &str, Option<&str>, &str)> = b
            .links
            .iter()
            .map(|l| (l.kind, l.raw.as_str(), l.anchor.as_deref(), l.text.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (LinkKind::RootRelative, "/notes/a.md", None, "a"),
                (
                    LinkKind::FileRelative,
                    "../b.md#Part%202",
                    Some("Part 2"),
                    "b"
                ),
                (LinkKind::FileRelative, "c.md", None, "c"),
                (LinkKind::Wiki, "w/one", None, "w/one"),
                (LinkKind::Wiki, "two#Sec", Some("Sec"), "Two"),
                (
                    LinkKind::External,
                    "https://example.com/auto",
                    None,
                    "https://example.com/auto"
                ),
                (
                    LinkKind::External,
                    "https://example.com/bare",
                    None,
                    "https://example.com/bare"
                ),
            ]
        );
        assert!(b.links.iter().all(|l| l.line == 3 && l.section == 0));
    }

    #[test]
    fn plain_text_keeps_link_text_and_drops_targets() {
        let src = "# T\n\nRead [the guide](guide.md), [[notes/rust-book]], [[x#y|alias]], \
                   ![diagram](img/d.png), <https://example.com> and see https://example.com/x.\n";
        let b = body(src);
        assert_eq!(
            b.sections[0].plain(),
            "Read the guide, rust book, alias, diagram,  and see ."
        );
        assert!(!b.sections[0].plain().contains("guide.md"));
    }

    #[test]
    fn links_in_code_are_ignored() {
        let src = "`[a](x.md)` and `[[w]]` and `https://example.com`\n\n```\n[b](y.md) [[v]] https://example.org\n```\n";
        assert!(body(src).links.is_empty());
    }

    #[test]
    fn links_record_line_and_section() {
        let b = body("pre [p](p.md)\n\n# A\n\n## B\ntext\n[x](x.md)\n");
        let got: Vec<(usize, usize)> = b.links.iter().map(|l| (l.line, l.section)).collect();
        assert_eq!(got, [(1, 0), (7, 2)]);
    }

    #[test]
    fn link_in_heading_belongs_to_that_section() {
        let b = body("# A\n## See [x](x.md)\n");
        assert_eq!(b.links[0].section, 1);
        assert_eq!(b.sections[1].trail, ["A", "See x"]);
    }

    #[test]
    fn blocks_keep_structure_and_lines() {
        let src = "body\n\n---\n\nmore\nstill more\n\n- a\n- b\n\n```\ncode\n```\n\n| h |\n|---|\n| c |\n";
        let b = body(src);
        let got: Vec<(usize, usize, &str)> = b.sections[0]
            .blocks
            .iter()
            .map(|x| (x.line_start, x.line_end, x.plain.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (1, 1, "body"),
                (5, 6, "more\nstill more"),
                (8, 8, "a"),
                (9, 9, "b"),
                (12, 12, "code"),
                (15, 15, "h"),
                (17, 17, "c"),
            ]
        );
    }

    #[test]
    fn blank_lines_at_code_block_edges_are_not_block_lines() {
        let b = body("# T\n\n```\n\n\ncode line\n\n\n```\n");
        let got: Vec<(usize, usize)> = b.sections[0]
            .blocks
            .iter()
            .map(|x| (x.line_start, x.line_end))
            .collect();
        assert_eq!(got, [(6, 6)]);
        assert_eq!(b.sections[0].blocks[0].plain, "code line");
    }

    #[test]
    fn block_lines_follow_the_source_lines_of_their_text() {
        let src = "> ```\n> \n> code\n> \n> \n> ```\n\n\
                   a <span\nclass=\"x\">b</span>\nc\n\n\
                   x `in\nline` y\nz\n";
        let b = body(src);
        let got: Vec<(usize, usize, &str)> = b.sections[0]
            .blocks
            .iter()
            .map(|x| (x.line_start, x.line_end, x.plain.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (3, 3, "code"),
                (8, 10, "a \nb\nc"),
                (12, 14, "x in line\n y\nz"),
            ]
        );
    }

    #[test]
    fn many_duplicate_headings_stay_linear() {
        let b = body(&"## Same\n".repeat(20_000));
        assert_eq!(
            b.sections.last().and_then(|s| s.anchor.as_deref()),
            Some("same-19999")
        );
    }

    #[test]
    fn footnotes_are_not_links() {
        let b = body("foo[^1]\n\n[^1]: note with [a](a.md)\n");
        let raws: Vec<&str> = b.links.iter().map(|l| l.raw.as_str()).collect();
        assert_eq!(raws, ["a.md"]);
        assert!(b.sections[0].plain().contains("note with a"));
    }

    #[test]
    fn wikilink_in_a_table_drops_the_pipe_escape() {
        let b = body("| a |\n|---|\n| [[notes/x\\|Alias]] |\n");
        let l = &b.links[0];
        assert_eq!((l.raw.as_str(), l.text.as_str()), ("notes/x", "Alias"));
    }

    #[test]
    fn images_and_embeds_are_links_marked_embed() {
        let b = body("![alt](img/a.png) ![[b.png]] [![inner](c.png)](/page.md) [t](x.md)\n");
        let got: Vec<(LinkKind, &str, &str, bool)> = b
            .links
            .iter()
            .map(|l| (l.kind, l.raw.as_str(), l.text.as_str(), l.embed))
            .collect();
        assert_eq!(
            got,
            [
                (LinkKind::FileRelative, "img/a.png", "alt", true),
                (LinkKind::Wiki, "b.png", "b.png", true),
                (LinkKind::RootRelative, "/page.md", "inner", false),
                (LinkKind::FileRelative, "c.png", "inner", true),
                (LinkKind::FileRelative, "x.md", "t", false),
            ]
        );
    }

    #[test]
    fn url_trimming() {
        assert_eq!(trim_url("https://x.org/a)."), "https://x.org/a");
        assert_eq!(trim_url("https://x.org/F_(b)"), "https://x.org/F_(b)");
        assert_eq!(trim_url("https://x.org/?q=1,"), "https://x.org/?q=1");
    }

    #[test]
    fn checkboxes_with_markers_depth_and_sections() {
        let src = "# Tasks\n\n- [ ] open\n- [x] done\n  - [-] cancelled\n    * [/] started @due(2026-01-01)\n+ [X] upper\n1. [ ] ordered\n1) [>] other\n- [ ]\n- not a task\n- [link](x.md) not a task\n- [x]no space\n\n## Later\n\n> - [ ] quoted\n\n```\n- [ ] in code\n```\n";
        let b = body(src);
        let got: Vec<(char, &str, usize, usize, usize)> = b
            .checkboxes
            .iter()
            .map(|c| (c.marker, c.text.as_str(), c.line, c.depth, c.section))
            .collect();
        assert_eq!(
            got,
            [
                (' ', "open", 3, 0, 0),
                ('x', "done", 4, 0, 0),
                ('-', "cancelled", 5, 1, 0),
                ('/', "started @due(2026-01-01)", 6, 2, 0),
                ('X', "upper", 7, 0, 0),
                (' ', "ordered", 8, 0, 0),
                ('>', "other", 9, 0, 0),
                (' ', "", 10, 0, 0),
                (' ', "quoted", 17, 0, 1),
            ]
        );
    }

    #[test]
    fn indented_top_level_items_are_checkboxes() {
        let src = "# T\n\n  * [x] a\n    - [ ] b\n - [-] c\n\n  1. [ ] d\n     + [/] e\n";
        let b = body(src);
        let got: Vec<(char, &str, usize, usize, usize)> = b
            .checkboxes
            .iter()
            .map(|c| (c.marker, c.text.as_str(), c.line, c.depth, c.section))
            .collect();
        assert_eq!(
            got,
            [
                ('x', "a", 3, 0, 0),
                (' ', "b", 4, 1, 0),
                ('-', "c", 5, 0, 0),
                (' ', "d", 7, 0, 0),
                ('/', "e", 8, 1, 0),
            ]
        );
    }

    #[test]
    fn tab_indented_nested_items_are_checkboxes() {
        let b = body("- [ ] a\n\t- [x] b\n\t\t* [-] c\n- x\n\t- [/] d\n");
        let got: Vec<(char, &str, usize, usize)> = b
            .checkboxes
            .iter()
            .map(|c| (c.marker, c.text.as_str(), c.line, c.depth))
            .collect();
        assert_eq!(
            got,
            [
                (' ', "a", 1, 0),
                ('x', "b", 2, 1),
                ('-', "c", 3, 2),
                ('/', "d", 5, 1)
            ]
        );
    }

    #[test]
    fn crlf_checkbox_text_has_no_carriage_return() {
        let b = body("- [ ] a\r\n- [x] b\r\n");
        let texts: Vec<&str> = b.checkboxes.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, ["a", "b"]);
    }

    #[test]
    fn offsets_shift_with_body_start() {
        let src = "---\na: 1\n---\n# T\n[x](x.md)\n";
        let b = parse(src, 13);
        assert_eq!(b.sections[0].bytes, 13..src.len());
        assert_eq!((b.sections[0].line_start, b.sections[0].line_end), (4, 5));
        assert_eq!(b.links[0].line, 5);
    }
}
