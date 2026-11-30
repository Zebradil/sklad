//! Links between documents and their resolution against the vault (plan 11
//! D1, plan 13 section 9). The only place that turns a link into a path.

use std::collections::{HashMap, HashSet};

use percent_encoding::percent_decode_str;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkKind {
    /// `[t](/a/b.md)`: relative to the vault root.
    RootRelative,
    /// `[t](../a.md)`, `[t](a.md)`, `[t](#anchor)`: relative to the source.
    FileRelative,
    /// `[[target]]`, `[[target#anchor|alias]]`.
    Wiki,
    /// A URL with a scheme, `<https://…>`, or a bare `https://…` in text.
    External,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub kind: LinkKind,
    /// The destination as written, fragment included. For a wikilink, the
    /// part before `|`.
    pub raw: String,
    /// The fragment without `#`, percent-decoded for markdown links. Always
    /// `None` for external links.
    pub anchor: Option<String>,
    pub text: String,
    /// 1-based, in file coordinates.
    pub line: usize,
    /// Index into `Document::sections`.
    pub section: usize,
    /// An image or `![[embed]]`: the target is shown in place, not linked.
    pub embed: bool,
}

impl Link {
    pub(crate) fn new(kind: LinkKind, mut raw: String, line: usize, section: usize) -> Self {
        if kind == LinkKind::Wiki {
            // In a table, `[[x\|alias]]` escapes the pipe; the `\` is not part of the target.
            raw.truncate(raw.trim_end_matches('\\').len());
        }
        let anchor = match kind {
            LinkKind::External => None,
            LinkKind::Wiki => raw.split_once('#').map(|(_, a)| a.trim().to_owned()),
            _ => raw
                .split_once('#')
                .map(|(_, a)| percent_decode_str(a).decode_utf8_lossy().into_owned()),
        };
        Self {
            kind,
            anchor: anchor.filter(|a| !a.is_empty()),
            raw,
            text: String::new(),
            line,
            section,
            embed: false,
        }
    }
}

impl Link {
    /// A wikilink to `raw` (`target`, `target#heading`), for callers that
    /// resolve a name that was not parsed from a document, such as a
    /// renderer or a lookup by name.
    pub fn wiki(raw: &str) -> Self {
        Self::new(LinkKind::Wiki, raw.to_owned(), 0, 0)
    }
}

/// Classifies a markdown link destination.
pub(crate) fn kind_of(dest: &str) -> LinkKind {
    let scheme = dest.split_once(':').is_some_and(|(s, _)| {
        s.starts_with(|c: char| c.is_ascii_alphabetic())
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    });
    if scheme || dest.starts_with("//") {
        LinkKind::External
    } else if dest.starts_with('/') {
        LinkKind::RootRelative
    } else {
        LinkKind::FileRelative
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// Vault-relative path of the target file or directory.
    pub path: String,
    pub anchor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unresolved {
    #[error("external link")]
    External,
    /// Carries the vault path that was looked up (markdown links) or the
    /// target as written (wikilinks).
    #[error("nothing at {0}")]
    NotFound(String),
    #[error("target escapes the vault root")]
    EscapesRoot,
    #[error("ambiguous target, candidates: {}", .0.join(", "))]
    Ambiguous(Vec<String>),
}

/// The vault's files, which links resolve against. Wikilinks name markdown
/// files without `.md` and other files with their extension.
#[derive(Debug, Clone, Default)]
pub struct VaultIndex {
    files: HashSet<String>,
    dirs: HashSet<String>,
    /// Lowercased wikilink name (path, without `.md` for markdown) → paths.
    by_name: HashMap<String, Vec<String>>,
    /// Lowercased last segment of the name → paths.
    by_stem: HashMap<String, Vec<String>>,
}

impl VaultIndex {
    /// `files`: vault-relative paths of every file, markdown or not.
    pub fn new<I, S>(files: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut index = Self::default();
        for path in files {
            let path = path.into();
            let mut dir = path.as_str();
            while let Some((parent, _)) = dir.rsplit_once('/') {
                index.dirs.insert(parent.to_owned());
                dir = parent;
            }
            let name = path.strip_suffix(".md").unwrap_or(&path).to_lowercase();
            let stem = name.rsplit('/').next().unwrap_or(&name).to_owned();
            index.by_stem.entry(stem).or_default().push(path.clone());
            index.by_name.entry(name).or_default().push(path.clone());
            index.files.insert(path);
        }
        for list in index.by_name.values_mut().chain(index.by_stem.values_mut()) {
            list.sort();
            list.dedup();
        }
        index
    }

    /// Whether `path` is a file or a directory holding one.
    pub fn contains(&self, path: &str) -> bool {
        self.files.contains(path) || self.dirs.contains(path)
    }
}

/// Resolves `link`, found in the document at vault path `from`.
///
/// Markdown links are exact: a path without `.md` also tries `<path>.md`,
/// then `<path>/index.md`, then the directory itself. Wikilinks match case-insensitively: by path
/// without `.md` (or `<path>/index`), then, for a bare name, by unique stem.
pub fn resolve(from: &str, link: &Link, index: &VaultIndex) -> Result<Resolved, Unresolved> {
    let target = link.raw.split('#').next().unwrap_or_default();
    let found = |path: String| {
        Ok(Resolved {
            path,
            anchor: link.anchor.clone(),
        })
    };
    // A note wins over an extensionless file of the same name.
    let pick = |candidates: &Vec<String>| {
        let notes: Vec<String> = candidates
            .iter()
            .filter(|p| p.ends_with(".md"))
            .cloned()
            .collect();
        let candidates = if notes.is_empty() {
            candidates.clone()
        } else {
            notes
        };
        match candidates.as_slice() {
            [one] => found(one.clone()),
            _ => Err(Unresolved::Ambiguous(candidates)),
        }
    };

    match link.kind {
        LinkKind::External => Err(Unresolved::External),
        LinkKind::Wiki => {
            let target = target.trim();
            if target.is_empty() {
                return found(from.to_owned());
            }
            let name = normalize("", target.strip_suffix(".md").unwrap_or(target))
                .ok_or(Unresolved::EscapesRoot)?
                .to_lowercase();
            let by_path = [name.clone(), format!("{name}/index")]
                .into_iter()
                .find_map(|key| index.by_name.get(&key));
            let by_stem = || {
                (!name.contains('/'))
                    .then(|| index.by_stem.get(&name))
                    .flatten()
            };
            match by_path.or_else(by_stem) {
                Some(candidates) => pick(candidates),
                None => Err(Unresolved::NotFound(target.to_owned())),
            }
        }
        LinkKind::RootRelative | LinkKind::FileRelative => {
            let target = target.split('?').next().unwrap_or_default();
            let target = percent_decode_str(target).decode_utf8_lossy();
            if target.is_empty() {
                return found(from.to_owned());
            }
            let base = match link.kind {
                LinkKind::RootRelative => "",
                _ => from.rsplit_once('/').map_or("", |(dir, _)| dir),
            };
            let path = normalize(base, &target).ok_or(Unresolved::EscapesRoot)?;
            let names_dir = matches!(target.rsplit('/').next(), Some("" | "." | ".."));
            let mut tries = Vec::new();
            if !names_dir {
                tries.push(path.clone());
            }
            if !path.ends_with(".md") {
                if !names_dir {
                    tries.push(format!("{path}.md"));
                }
                tries.push(if path.is_empty() {
                    "index.md".to_owned()
                } else {
                    format!("{path}/index.md")
                });
            }
            match tries.into_iter().find(|p| index.files.contains(p)) {
                Some(p) => found(p),
                // The empty path is the vault root.
                None if path.is_empty() || index.dirs.contains(&path) => found(path),
                None => Err(Unresolved::NotFound(path)),
            }
        }
    }
}

/// Resolves an href as written in a markdown link, for callers that have no
/// `Link`, such as a renderer.
pub fn resolve_href(from: &str, href: &str, index: &VaultIndex) -> Result<Resolved, Unresolved> {
    resolve(
        from,
        &Link::new(kind_of(href), href.to_owned(), 0, 0),
        index,
    )
}

/// Joins `target` onto `base` and folds `.` and `..`. `None` when the
/// result would leave the root.
fn normalize(base: &str, target: &str) -> Option<String> {
    let mut parts: Vec<&str> = base.split('/').filter(|s| !s.is_empty()).collect();
    for segment in target.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    Some(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index() -> VaultIndex {
        VaultIndex::new([
            "index.md",
            "notes/alpha.md",
            "notes/my note.md",
            "notes/beta.md",
            "archive/beta.md",
            "projects/widget/index.md",
            "Docs/Guide.md",
            "notes/alpha.py",
            "assets/img/diagram.png",
            "assets/img/photo.jpg",
            "archive/old/photo.jpg",
            "misc/run.md",
            "scripts/run",
            "notes/gamma",
            "notes/gamma.md",
            "docs.md",
            "docs/page.md",
        ])
    }

    fn link(kind: LinkKind, raw: &str) -> Link {
        Link::new(kind, raw.to_owned(), 1, 0)
    }

    fn md(from: &str, raw: &str) -> Result<Resolved, Unresolved> {
        resolve(from, &link(kind_of(raw), raw), &index())
    }

    fn wiki(raw: &str) -> Result<Resolved, Unresolved> {
        resolve("notes/alpha.md", &link(LinkKind::Wiki, raw), &index())
    }

    fn ok(path: &str, anchor: Option<&str>) -> Result<Resolved, Unresolved> {
        Ok(Resolved {
            path: path.to_owned(),
            anchor: anchor.map(str::to_owned),
        })
    }

    #[test]
    fn classifies_destinations() {
        assert_eq!(kind_of("https://example.com"), LinkKind::External);
        assert_eq!(kind_of("mailto:a@example.com"), LinkKind::External);
        assert_eq!(kind_of("//example.com/x"), LinkKind::External);
        assert_eq!(kind_of("/notes/alpha.md"), LinkKind::RootRelative);
        assert_eq!(kind_of("../alpha.md"), LinkKind::FileRelative);
        assert_eq!(kind_of("#top"), LinkKind::FileRelative);
        assert_eq!(kind_of("a/b:c.md"), LinkKind::FileRelative);
    }

    #[test]
    fn root_relative_resolves_from_the_root() {
        assert_eq!(
            md("notes/beta.md", "/notes/alpha.md"),
            ok("notes/alpha.md", None)
        );
        assert_eq!(md("a/b/c.md", "/index.md#top"), ok("index.md", Some("top")));
        assert_eq!(
            md("notes/beta.md", "/projects/widget"),
            ok("projects/widget/index.md", None)
        );
        assert_eq!(
            md("notes/beta.md", "/projects/widget/"),
            ok("projects/widget/index.md", None)
        );
        assert_eq!(md("notes/beta.md", "/"), ok("index.md", None));
    }

    #[test]
    fn file_relative_resolves_from_the_source_dir() {
        assert_eq!(md("notes/beta.md", "alpha.md"), ok("notes/alpha.md", None));
        assert_eq!(md("notes/beta.md", "./alpha"), ok("notes/alpha.md", None));
        assert_eq!(
            md("archive/beta.md", "../notes/alpha.md"),
            ok("notes/alpha.md", None)
        );
        assert_eq!(
            md("index.md", "notes/alpha.md?x=1#Sec"),
            ok("notes/alpha.md", Some("Sec"))
        );
        assert_eq!(
            md("notes/beta.md", "#local"),
            ok("notes/beta.md", Some("local"))
        );
    }

    #[test]
    fn percent_decodes_markdown_targets() {
        assert_eq!(
            md("index.md", "notes/my%20note.md#a%20b"),
            ok("notes/my note.md", Some("a b"))
        );
    }

    #[test]
    fn dot_dot_cannot_escape_the_root() {
        assert_eq!(md("index.md", "../x.md"), Err(Unresolved::EscapesRoot));
        assert_eq!(
            md("notes/beta.md", "../../x.md"),
            Err(Unresolved::EscapesRoot)
        );
        assert_eq!(
            md("notes/beta.md", "/../x.md"),
            Err(Unresolved::EscapesRoot)
        );
        assert_eq!(wiki("../x"), Err(Unresolved::EscapesRoot));
    }

    #[test]
    fn missing_and_external_targets() {
        assert_eq!(
            md("notes/beta.md", "gone.md"),
            Err(Unresolved::NotFound("notes/gone.md".to_owned()))
        );
        assert_eq!(
            md("notes/beta.md", "https://example.com/x.md"),
            Err(Unresolved::External)
        );
        // Markdown links are case-sensitive, wikilinks are not.
        assert!(md("index.md", "docs/guide.md").is_err());
    }

    #[test]
    fn wikilinks_match_path_then_unique_stem() {
        assert_eq!(wiki("notes/alpha"), ok("notes/alpha.md", None));
        assert_eq!(wiki("notes/alpha.md"), ok("notes/alpha.md", None));
        assert_eq!(wiki("docs/guide"), ok("Docs/Guide.md", None));
        assert_eq!(
            wiki("Alpha#Some Heading"),
            ok("notes/alpha.md", Some("Some Heading"))
        );
        assert_eq!(wiki("GUIDE"), ok("Docs/Guide.md", None));
        assert_eq!(
            wiki("projects/widget"),
            ok("projects/widget/index.md", None)
        );
        assert_eq!(wiki("#Local"), ok("notes/alpha.md", Some("Local")));
        assert_eq!(wiki("notes/beta"), ok("notes/beta.md", None));
        assert_eq!(
            wiki("other/alpha"),
            Err(Unresolved::NotFound("other/alpha".to_owned()))
        );
    }

    #[test]
    fn non_markdown_files_and_directories_resolve() {
        assert_eq!(md("notes/beta.md", "alpha.py"), ok("notes/alpha.py", None));
        assert_eq!(md("index.md", "assets/img/"), ok("assets/img", None));
        assert_eq!(md("index.md", "/assets"), ok("assets", None));
        assert_eq!(
            md("index.md", "projects/widget/"),
            ok("projects/widget/index.md", None)
        );
        assert!(index().contains("assets/img") && !index().contains("assets/im"));
        assert_eq!(
            md("index.md", "assets/none/"),
            Err(Unresolved::NotFound("assets/none".to_owned()))
        );
    }

    #[test]
    fn the_vault_root_is_a_directory() {
        let index = VaultIndex::new(["notes/a.md"]);
        let root = || ok("", None);
        assert_eq!(resolve_href("notes/a.md", "/", &index), root());
        assert_eq!(resolve_href("notes/a.md", "..", &index), root());
        assert_eq!(resolve_href("notes/a.md", "../", &index), root());
    }

    #[test]
    fn a_trailing_slash_names_the_directory_not_the_note() {
        assert_eq!(md("index.md", "docs/"), ok("docs", None));
        assert_eq!(md("index.md", "docs"), ok("docs.md", None));
        assert_eq!(md("notes/beta.md", "."), ok("notes", None));
        assert_eq!(
            md("archive/beta.md", "../projects/widget/"),
            ok("projects/widget/index.md", None)
        );
    }

    #[test]
    fn notes_win_over_extensionless_files() {
        assert_eq!(wiki("run"), ok("misc/run.md", None));
        assert_eq!(wiki("notes/gamma"), ok("notes/gamma.md", None));
        assert_eq!(wiki("scripts/run"), ok("scripts/run", None));
    }

    #[test]
    fn wikilinks_reach_other_files_only_by_full_name() {
        assert_eq!(wiki("diagram.png"), ok("assets/img/diagram.png", None));
        assert_eq!(wiki("alpha"), ok("notes/alpha.md", None));
        assert_eq!(wiki("notes/alpha.py"), ok("notes/alpha.py", None));
        assert!(matches!(wiki("photo.jpg"), Err(Unresolved::Ambiguous(c)) if c.len() == 2));
    }

    #[test]
    fn escaped_table_pipe_is_not_part_of_a_wiki_target() {
        let l = link(LinkKind::Wiki, "notes/alpha#Part\\");
        assert_eq!(
            (l.raw.as_str(), l.anchor.as_deref()),
            ("notes/alpha#Part", Some("Part"))
        );
        assert_eq!(wiki("notes/alpha\\"), ok("notes/alpha.md", None));
    }

    #[test]
    fn resolves_bare_hrefs() {
        let index = index();
        assert_eq!(
            resolve_href("notes/beta.md", "alpha.md#x", &index),
            ok("notes/alpha.md", Some("x"))
        );
        assert_eq!(
            resolve_href("notes/beta.md", "/projects/widget", &index),
            ok("projects/widget/index.md", None)
        );
        assert_eq!(
            resolve_href("notes/beta.md", "https://example.com", &index),
            Err(Unresolved::External)
        );
    }

    #[test]
    fn ambiguous_stem_lists_candidates() {
        assert_eq!(
            wiki("beta"),
            Err(Unresolved::Ambiguous(vec![
                "archive/beta.md".to_owned(),
                "notes/beta.md".to_owned()
            ]))
        );
    }

    #[test]
    fn wiki_constructor_resolves_like_a_parsed_wikilink() {
        let link = Link::wiki("alpha#Some heading");
        assert_eq!(link.anchor.as_deref(), Some("Some heading"));
        assert_eq!(
            resolve("misc/run.md", &link, &index()).map(|r| r.path),
            Ok("notes/alpha.md".to_owned())
        );
    }
}
