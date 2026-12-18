//! Owner-tier navigation: the sidebar tree built from the index.
//!
//! Never rendered on the share tier — the tree is a map of the whole vault.

use std::collections::BTreeMap;

use maud::{Markup, PreEscaped, html};
use sklad_core::Document;
use sklad_framework::{Framework, Group};

use super::render::url_path_of;

/// One note, reduced to what the web pages show.
pub struct Entry {
    pub path: String,
    /// Empty for a note no kind claims.
    pub kind: String,
    /// Its state is in the kind's active group.
    pub active: bool,
    pub archived: bool,
    pub tags: Vec<String>,
    pub title: String,
    /// File modification time, epoch seconds.
    pub mtime: i64,
}

impl Entry {
    pub fn new(fw: &Framework, doc: &Document, mtime: i64) -> Self {
        let class = fw.classify(&doc.path);
        let active = class.as_ref().is_some_and(|c| {
            fw.kind(&c.kind)
                .and_then(|k| k.state.as_ref())
                .and_then(|st| {
                    doc.frontmatter
                        .get(&st.field)?
                        .as_str()
                        .and_then(|v| st.group(v))
                })
                == Some(Group::Active)
        });
        let tags = match doc.frontmatter.get("tags") {
            Some(serde_json::Value::Array(a)) => a
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
            _ => Vec::new(),
        };
        Self {
            path: doc.path.clone(),
            kind: class.as_ref().map(|c| c.kind.clone()).unwrap_or_default(),
            active,
            archived: class.is_some_and(|c| c.archived),
            tags,
            title: doc.title.clone(),
            mtime,
        }
    }
}

/// A directory or a note. A folder project is one node: its `index.md`
/// supplies the link and title, its other notes are the children.
#[derive(Default)]
struct Node<'a> {
    /// Vault path without `.md` (`projects/big`), used to tell whether the
    /// current page sits inside this node.
    key: String,
    link: Option<&'a Entry>,
    children: BTreeMap<String, Node<'a>>,
}

impl<'a> Node<'a> {
    fn insert(&mut self, entry: &'a Entry) {
        let without_ext = entry.path.strip_suffix(".md").unwrap_or(&entry.path);
        let (dirs, leaf) = match without_ext.rsplit_once('/') {
            Some((dirs, "index")) => (dirs, None),
            Some((dirs, leaf)) => (dirs, Some(leaf)),
            None => return,
        };

        let mut node = self;
        let mut key = String::new();
        for part in dirs.split('/').chain(leaf) {
            if !key.is_empty() {
                key.push('/');
            }
            key.push_str(part);
            node = node.children.entry(part.to_owned()).or_default();
            node.key.clone_from(&key);
        }
        node.link = Some(entry);
    }

    fn contains(&self, current: &str) -> bool {
        current == self.key
            || current
                .strip_prefix(self.key.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    }
}

impl Node<'_> {
    /// Items below this node, as a reader counts them: a folder note (a
    /// folder project) is one item however many pages it holds, a plain
    /// folder is the items inside it.
    fn count(&self) -> usize {
        self.children
            .values()
            .map(|kid| if kid.link.is_some() { 1 } else { kid.count() })
            .sum()
    }
}

/// A directory name as a label: `home-lab` → `Home lab`, and a directory
/// bound to a month placeholder (`{mm}`) → `September`.
pub fn folder_label(fw: &Framework, key: &str) -> String {
    let name = key.rsplit('/').next().unwrap_or(key);
    if fw.segment_placeholder(key) == Some("mm")
        && let Ok(month @ 1..=12) = name.parse::<usize>()
    {
        return MONTHS[month - 1].to_owned();
    }
    let spaced = name.replace(['-', '_'], " ");
    let mut chars = spaced.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// Whether the folders under `node` are dates, so newest goes first.
fn dated(fw: &Framework, node: &Node) -> bool {
    node.children
        .values()
        .next()
        .and_then(|kid| fw.segment_placeholder(&kid.key))
        .is_some_and(|p| matches!(p, "yyyy" | "mm" | "dd"))
}

pub const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

pub const ICON_SEARCH: PreEscaped<&str> = PreEscaped(
    r#"<svg aria-hidden="true" width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><circle cx="11" cy="11" r="7"/><path d="m20 20-3.5-3.5"/></svg>"#,
);
const ICON_CHEVRON: PreEscaped<&str> = PreEscaped(
    r#"<svg class="chev" aria-hidden="true" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m9 6 6 6-6 6"/></svg>"#,
);
const ICON_CLOSE: PreEscaped<&str> = PreEscaped(
    r#"<svg aria-hidden="true" width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M6 6l12 12M18 6 6 18"/></svg>"#,
);
const ICON_AUTO: PreEscaped<&str> = PreEscaped(
    r#"<svg aria-hidden="true" width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><rect x="3" y="4" width="18" height="13" rx="2"/><path d="M8 21h8"/></svg>"#,
);
const ICON_LIGHT: PreEscaped<&str> = PreEscaped(
    r#"<svg aria-hidden="true" width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><circle cx="12" cy="12" r="4"/><path d="M12 2v2M12 20v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2 12h2M20 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4"/></svg>"#,
);
const ICON_DARK: PreEscaped<&str> = PreEscaped(
    r#"<svg aria-hidden="true" width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linejoin="round"><path d="M20 14.5A8 8 0 1 1 9.5 4a6.5 6.5 0 0 0 10.5 10.5z"/></svg>"#,
);
const ICON_WIDE: PreEscaped<&str> = PreEscaped(
    r#"<svg aria-hidden="true" width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12h18M7 8l-4 4 4 4M17 8l4 4-4 4"/></svg>"#,
);
pub const ICON_MENU: PreEscaped<&str> = PreEscaped(
    r#"<svg aria-hidden="true" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M4 7h16M4 12h16M4 17h16"/></svg>"#,
);

/// The sklad tile mark: shelves drawn as an S, one amber crate. The tile and
/// the muted crate take their colours from the stylesheet, per theme.
/// A copy of the shapes in `docs/src/assets/mark-on-light.svg`, the mark's
/// source.
const BRAND_MARK: PreEscaped<&str> = PreEscaped(
    r##"<svg class="brand-mark" aria-hidden="true" width="28" height="28" viewBox="0 0 64 64"><rect class="tile" width="64" height="64" rx="14"/><g fill="#F3F1EA"><rect x="14" y="11" width="36" height="5" rx="1"/><rect x="14" y="11" width="5" height="24" rx="1"/><rect x="14" y="30" width="36" height="5" rx="1"/><rect x="45" y="30" width="5" height="24" rx="1"/><rect x="14" y="49" width="36" height="5" rx="1"/><rect x="22" y="20" width="10" height="10" rx="1"/><rect x="32" y="39" width="10" height="10" rx="1"/></g><rect x="34" y="23" width="7" height="7" rx="1" fill="#F0A43A"/><rect class="crate" x="23" y="42" width="7" height="7" rx="1"/></svg>"##,
);

/// The sklad mark and wordmark, linking home.
pub fn brand() -> Markup {
    html! {
        a ."brand" href="/" {
            (BRAND_MARK)
            span ."wordmark" { "sklad" }
            span ."brand-sub" { "knowledge base" }
        }
    }
}

/// The sidebar for a page at `current` (a vault path, or `""` on pages that
/// are not notes): one section per kind, in definition order, then the
/// archive.
pub fn sidebar(fw: &Framework, entries: &[Entry], current: &str) -> Markup {
    // The vault path itself: once `.md` is gone, `projects/finished.md`
    // reads like the folder `projects/finished/`.
    let in_archive = fw.archive_prefix().is_some_and(|p| current.starts_with(p));
    let current = current.strip_suffix(".md").unwrap_or(current);
    let current = current.strip_suffix("/index").unwrap_or(current);
    let sections: Vec<(&str, bool, Node)> = fw
        .kinds()
        .iter()
        .map(|kind| {
            let mut root = Node::default();
            for entry in entries
                .iter()
                .filter(|e| e.kind == kind.name && !e.archived)
            {
                root.insert(entry);
            }
            (kind.label.as_str(), kind.nav.open, root)
        })
        .collect();
    let mut archived = Node::default();
    for entry in entries.iter().filter(|e| e.archived) {
        archived.insert(entry);
    }
    // The prefix may be nested (`projects/finished/`): the section is the
    // prefix's own node, not its first segment.
    let archive = fw.archive_prefix().and_then(|p| {
        p.trim_end_matches('/')
            .split('/')
            .try_fold(&archived, |node, part| node.children.get(part))
    });
    let sections = sections
        .iter()
        .flat_map(|(label, open, root)| {
            root.children
                .values()
                .map(move |s| (*label, *open || s.contains(current), s))
        })
        .chain(archive.map(|s| ("Archive", in_archive, s)));

    html! {
        nav #nav ."sidebar" aria-label="Knowledge base" {
            // Only shown when the sidebar is the off-canvas menu on a phone.
            // Any fragment other than #nav closes it; `_` names no element,
            // so the page does not scroll.
            a ."close" href="#_" aria-label="Close menu" { (ICON_CLOSE) }
            (brand())
            (search_form("", true))
            @for (label, open, section) in sections {
                details ."section" open[open] {
                    summary {
                        // A section folder's own `index.md` links from its label.
                        @match section.link {
                            Some(entry) => a href=(url_path_of(&entry.path)) { (label) },
                            None => span { (label) },
                        }
                        span ."n" { (section.count()) }
                    }
                    (children(fw, section, current, dated(fw, section), "tree"))
                }
            }
            a ."side-link" href="/links" { (super::ICON_LINK) "Shared links" }
            (controls())
        }
    }
}

/// Theme and width switches, shared by the sidebar and the share bar.
pub fn controls() -> Markup {
    html! {
        // Wired up, and unhidden, by the page script.
        div ."controls" hidden {
            div role="group" aria-label="Theme" {
                button type="button" data-theme-choice="" aria-label="Follow system theme" title="System" { (ICON_AUTO) }
                button type="button" data-theme-choice="light" aria-label="Light theme" title="Light" { (ICON_LIGHT) }
                button type="button" data-theme-choice="dark" aria-label="Dark theme" title="Dark" { (ICON_DARK) }
            }
            button #wide-toggle type="button" aria-pressed="false" aria-label="Full width" title="Full width" { (ICON_WIDE) }
        }
    }
}

/// The search box. `shortcut` adds the `/` hint the page script answers to.
pub fn search_form(query: &str, shortcut: bool) -> Markup {
    html! {
        form ."search" action="/search" method="get" role="search" {
            (ICON_SEARCH)
            input type="search" name="q" value=(query) placeholder="Search" aria-label="Search" autocomplete="off";
            @if shortcut { kbd aria-hidden="true" { "/" } }
        }
    }
}

/// Dated folders are listed newest first; everything else alphabetically.
fn children(fw: &Framework, node: &Node, current: &str, newest_first: bool, class: &str) -> Markup {
    let mut kids: Vec<&Node> = node.children.values().collect();
    if newest_first {
        kids.reverse();
    }
    html! {
        ul class=[(!class.is_empty()).then_some(class)] {
            @for kid in kids {
                li { (item(fw, kid, current, newest_first)) }
            }
        }
    }
}

fn item(fw: &Framework, node: &Node, current: &str, newest_first: bool) -> Markup {
    let label = html! {
        @match node.link {
            Some(entry) => a href=(url_path_of(&entry.path)) title=(entry.title)
                aria-current=[(node.key == current).then_some("page")] {
                span ."label" { (entry.title) }
                @if !node.children.is_empty() { span ."n" { (node.count()) } }
            },
            None => span ."leaf" {
                span ."label" { (folder_label(fw, &node.key)) }
                span ."n" { (node.count()) }
            },
        }
    };
    html! {
        @if node.children.is_empty() {
            (label)
        } @else {
            details open[node.contains(current)] {
                summary { (ICON_CHEVRON) (label) }
                (children(fw, node, current, newest_first, ""))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::test_framework;

    fn entry(path: &str, title: &str) -> Entry {
        let fw = test_framework();
        Entry {
            path: path.to_owned(),
            kind: fw.classify(path).map(|c| c.kind).unwrap_or_default(),
            active: false,
            archived: false,
            tags: vec![],
            title: title.to_owned(),
            mtime: 0,
        }
    }

    #[test]
    fn folder_project_is_one_node_with_its_pages_inside() {
        let entries = [
            entry("projects/big/index.md", "Big"),
            entry("projects/big/notes.md", "Notes"),
            entry("projects/small.md", "Small"),
            entry("projects/big/more.md", "More"),
        ];
        let html = sidebar(&test_framework(), &entries, "projects/big/notes.md").into_string();
        assert!(
            html.contains(
                r#"<a href="/projects/big" title="Big"><span class="label">Big</span><span class="n">2</span></a></summary>"#
            ),
            "{html}"
        );
        assert!(
            html.contains(r#"<a href="/projects/big/notes" title="Notes" aria-current="page">"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<a href="/projects/small" title="Small">"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<details class="section" open><summary><span>Projects</span><span class="n">2</span></summary>"#),
            "{html}"
        );
    }

    #[test]
    fn only_the_current_branch_of_a_closed_section_opens() {
        let entries = [
            entry("journal/2026/05/2026-05-14.md", "May"),
            entry("journal/2026/06/2026-06-01.md", "June"),
        ];
        let fw = test_framework();
        let html = sidebar(&fw, &entries, "journal/2026/06/2026-06-01.md").into_string();
        assert!(
            html.contains(r#"<details class="section" open><summary><span>Journal</span>"#),
            "{html}"
        );
        // Month folders are named, and only the current one is open.
        let folder_opener = |month: &str| {
            let at = html
                .find(&format!(
                    r#"<span class="label">{month}</span><span class="n">1</span>"#
                ))
                .unwrap();
            let details = html[..at].rfind("<details").unwrap();
            html[details..at].starts_with("<details open>")
        };
        assert!(folder_opener("June"), "{html}");
        assert!(!folder_opener("May"), "{html}");
        // Newest first.
        assert!(
            html.find("June").unwrap() < html.find("May").unwrap(),
            "{html}"
        );
        // A closed section stays closed away from its pages.
        let html = sidebar(&fw, &entries, "").into_string();
        assert!(
            html.contains(r#"<details class="section"><summary><span>Journal</span>"#),
            "{html}"
        );
    }

    #[test]
    fn a_sibling_sharing_a_name_prefix_is_not_an_ancestor() {
        let mut root = Node::default();
        let e = entry("projects/big/index.md", "Big");
        root.insert(&e);
        let big = &root.children["projects"].children["big"];
        assert!(big.contains("projects/big"));
        assert!(big.contains("projects/big/notes"));
        assert!(!big.contains("projects/bigger"));
    }

    #[test]
    fn folder_labels_read_as_words() {
        let fw = test_framework();
        assert_eq!(folder_label(&fw, "reference/home-lab"), "Home lab");
        assert_eq!(folder_label(&fw, "reference/coffee"), "Coffee");
        assert_eq!(folder_label(&fw, "journal/2026/09"), "September");
        assert_eq!(folder_label(&fw, "journal/2026"), "2026");
        assert_eq!(folder_label(&fw, "reference/09"), "09");
    }

    #[test]
    fn unclassified_notes_stay_out_and_archived_ones_get_their_own_section() {
        let mut archived = entry("archive/projects/old.md", "Old");
        archived.archived = true;
        let entries = [entry("README.md", "Readme"), archived];
        let fw = test_framework();
        let html = sidebar(&fw, &entries, "").into_string();
        assert!(!html.contains("Readme"), "{html}");
        assert!(!html.contains("<summary><span>Projects"), "{html}");
        assert!(html.contains("<summary><span>Archive</span>"), "{html}");
        assert!(html.contains(r#"href="/archive/projects/old""#), "{html}");
        assert!(!html.contains("<details class=\"section\" open"), "{html}");
        // Opened when the current page is archived.
        let html = sidebar(&fw, &entries, "archive/projects/old.md").into_string();
        assert!(html.contains("<details class=\"section\" open"), "{html}");
    }

    #[test]
    fn the_archive_root_note_links_from_the_section_label() {
        let mut root = entry("archive/index.md", "Archive home");
        root.archived = true;
        let mut old = entry("archive/projects/old.md", "Old");
        old.archived = true;
        let html = sidebar(&test_framework(), &[root, old], "").into_string();
        assert!(
            html.contains(r#"<summary><a href="/archive">Archive</a>"#),
            "{html}"
        );
    }

    #[test]
    fn a_nested_archive_prefix_opens_only_for_archived_pages() {
        let fixture =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/know-mini/.kb");
        let vault = tempfile::tempdir().unwrap();
        let kb = vault.path().join(".kb");
        std::fs::create_dir_all(kb.join("templates")).unwrap();
        for t in std::fs::read_dir(fixture.join("templates")).unwrap() {
            let t = t.unwrap().path();
            std::fs::copy(&t, kb.join("templates").join(t.file_name().unwrap())).unwrap();
        }
        let toml = std::fs::read_to_string(fixture.join("framework.toml")).unwrap();
        let toml = toml.replace(r#"prefix = "archive/""#, r#"prefix = "projects/finished/""#);
        std::fs::write(kb.join("framework.toml"), toml).unwrap();
        let fw = Framework::load(vault.path()).unwrap();

        let live = Entry {
            kind: "project".to_owned(),
            ..entry("projects/live.md", "Live")
        };
        let old = Entry {
            kind: "project".to_owned(),
            archived: true,
            ..entry("projects/finished/old.md", "Old")
        };
        let entries = [live, old];
        let closed = r#"<details class="section"><summary><span>Archive</span>"#;
        let open = r#"<details class="section" open><summary><span>Archive</span>"#;

        let html = sidebar(&fw, &entries, "projects/live.md").into_string();
        assert!(html.contains(closed), "{html}");
        // A live file named like the prefix folder is not archived.
        let html = sidebar(&fw, &entries, "projects/finished.md").into_string();
        assert!(html.contains(closed), "{html}");
        let html = sidebar(&fw, &entries, "projects/finished/old.md").into_string();
        assert!(html.contains(open), "{html}");
    }
}
