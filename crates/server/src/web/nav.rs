//! Owner-tier navigation: the sidebar tree built from the index.
//!
//! Never rendered on the share tier — the tree is a map of the whole vault.

use std::collections::BTreeMap;

use kbmcp_storage::index::EntityRow;
use maud::{Markup, html};

use super::render::{first_heading, url_path_of};

/// Top-level directories shown in the sidebar, in display order. Anything
/// else the index holds (templates) stays out of the tree.
const SECTIONS: [(&str, &str); 6] = [
    ("projects", "Projects"),
    ("areas", "Areas"),
    ("reference", "Reference"),
    ("people", "People"),
    ("journal", "Journal"),
    ("inbox", "Inbox"),
];

/// Sections expanded even when the current page lives elsewhere.
const OPEN_BY_DEFAULT: [&str; 2] = ["projects", "areas"];

/// One indexed note, reduced to what the web pages show.
pub struct Entry {
    pub path: String,
    pub kind: String,
    pub status: Option<String>,
    pub tags: Vec<String>,
    pub title: String,
}

impl From<EntityRow> for Entry {
    fn from(row: EntityRow) -> Self {
        let title = first_heading(&row.body_text).unwrap_or_else(|| file_stem(&row.path));
        Self {
            tags: serde_json::from_str(&row.tags_json).unwrap_or_default(),
            path: row.path,
            kind: row.kind,
            status: row.status,
            title,
        }
    }
}

fn file_stem(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_suffix(".md").unwrap_or(name).to_owned()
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

/// The sidebar for a page at `current` (a vault path, or `""` on pages that
/// are not notes).
pub fn sidebar(entries: &[Entry], current: &str) -> Markup {
    let mut root = Node::default();
    for entry in entries {
        root.insert(entry);
    }
    let current = current.strip_suffix(".md").unwrap_or(current);
    let current = current.strip_suffix("/index").unwrap_or(current);

    html! {
        nav #nav ."sidebar" aria-label="Knowledge base" {
            a ."home" href="/" { "Knowledge base" }
            div ."controls" {
                button #theme-toggle type="button" hidden { "Theme: auto" }
                button #wide-toggle type="button" aria-pressed="false" hidden { "Wide" }
            }
            (search_form(""))
            @for (dir, label) in SECTIONS {
                @if let Some(section) = root.children.get(dir) {
                    details open[OPEN_BY_DEFAULT.contains(&dir) || section.contains(current)] {
                        summary { (label) }
                        (children(section, current, dir == "journal"))
                    }
                }
            }
        }
    }
}

pub fn search_form(query: &str) -> Markup {
    html! {
        form ."search" action="/search" method="get" role="search" {
            input type="search" name="q" value=(query) placeholder="Search" aria-label="Search";
        }
    }
}

/// Journal days are listed newest first; everything else alphabetically.
fn children(node: &Node, current: &str, newest_first: bool) -> Markup {
    let mut kids: Vec<&Node> = node.children.values().collect();
    if newest_first {
        kids.reverse();
    }
    html! {
        ul {
            @for kid in kids {
                li { (item(kid, current, newest_first)) }
            }
        }
    }
}

fn item(node: &Node, current: &str, newest_first: bool) -> Markup {
    let name = node.key.rsplit('/').next().unwrap_or(&node.key);
    let label = html! {
        @match node.link {
            Some(entry) => a href=(url_path_of(&entry.path)) aria-current=[(node.key == current).then_some("page")] {
                (entry.title)
            },
            None => span { (name) },
        }
    };
    html! {
        @if node.children.is_empty() {
            (label)
        } @else {
            details open[node.contains(current)] {
                summary { (label) }
                (children(node, current, newest_first))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, title: &str) -> Entry {
        Entry {
            path: path.to_owned(),
            kind: String::new(),
            status: None,
            tags: vec![],
            title: title.to_owned(),
        }
    }

    #[test]
    fn folder_project_is_one_node_with_its_pages_inside() {
        let entries = [
            entry("projects/big/index.md", "Big"),
            entry("projects/big/notes.md", "Notes"),
            entry("projects/small.md", "Small"),
        ];
        let html = sidebar(&entries, "projects/big/notes.md").into_string();
        assert!(
            html.contains(r#"<summary><a href="/projects/big">Big</a></summary>"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<a href="/projects/big/notes" aria-current="page">Notes</a>"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<a href="/projects/small">Small</a>"#),
            "{html}"
        );
    }

    #[test]
    fn only_the_current_branch_of_a_closed_section_opens() {
        let entries = [
            entry("journal/2026/05/2026-05-14.md", "May"),
            entry("journal/2026/06/2026-06-01.md", "June"),
        ];
        let html = sidebar(&entries, "journal/2026/06/2026-06-01.md").into_string();
        assert!(html.contains("<details open><summary>Journal"), "{html}");
        assert!(html.contains("<details><summary><span>05</span>"), "{html}");
        // Newest first.
        assert!(
            html.find("June").unwrap() < html.find("May").unwrap(),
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
    fn templates_stay_out_of_the_tree() {
        let entries = [entry("templates/daily.md", "Daily")];
        assert!(!sidebar(&entries, "").into_string().contains("Daily"));
    }
}
