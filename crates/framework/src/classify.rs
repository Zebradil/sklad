//! Classification and kind filters (plan 12 §1.3 rules, §7).

use kbmcp_core::{Filter, Op, Where};
use serde::Serialize;

use crate::Framework;
use crate::def::{Group, KindDef};
use crate::pattern::{Bindings, Pattern};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Entry,
    Member,
}

/// Where a path belongs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Classification {
    pub kind: String,
    /// The unit's file stem or directory name.
    pub id: String,
    /// The unit's file, or its directory, as it lies in the vault.
    pub unit_path: String,
    /// The unit's entry file (for a file unit, `unit_path`).
    pub entry: String,
    pub role: Role,
    /// Under the `[archive]` prefix.
    pub archived: bool,
    pub bindings: Bindings,
}

/// Which side of the archive mirror a filter covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Live,
    Archived,
    Both,
}

pub(crate) enum Place {
    /// Hidden, the templates directory, or a member `ignore` match: never
    /// read.
    Skipped,
    /// Prose under `[vault] docs`: links are checked, no kind applies.
    Doc,
    Unit(Classification),
    Unclassified,
}

/// How a kind's patterns match a path (archive prefix removed).
pub(crate) struct Claim<'p> {
    /// The file, or the unit directory.
    pub unit: &'p str,
    /// The path inside a directory unit.
    pub inner: Option<&'p str>,
    pub bindings: Bindings,
    pub id: String,
}

impl KindDef {
    /// `file` first, then the shortest prefix directory matching `dir`.
    pub(crate) fn claim<'p>(&self, rest: &'p str) -> Option<Claim<'p>> {
        let claim = |pattern: &Pattern, unit: &'p str, inner, bindings: Bindings| Claim {
            id: id(pattern, unit, &bindings),
            unit,
            inner,
            bindings,
        };
        if let Some(file) = &self.file
            && let Some(bindings) = file.matches(rest)
        {
            return Some(claim(file, rest, None, bindings));
        }
        let dir = self.dir.as_ref()?;
        rest.match_indices('/').find_map(|(i, _)| {
            dir.matches(&rest[..i])
                .map(|bindings| claim(dir, &rest[..i], Some(&rest[i + 1..]), bindings))
        })
    }
}

/// The file stem or directory name; under `{path}`, where the stem is not
/// unique, the unit path from the first placeholder on (ADR 0001 §5).
fn id(pattern: &Pattern, unit: &str, bindings: &Bindings) -> String {
    let unit = unit.strip_suffix(".md").unwrap_or(unit);
    if bindings.contains_key("path") {
        unit.get(pattern.literal_prefix().len()..)
            .unwrap_or(unit)
            .to_owned()
    } else {
        unit.rsplit('/').next().unwrap_or(unit).to_owned()
    }
}

impl Framework {
    /// Whether the walk skips `path`, existing or not: hidden, the
    /// templates directory, `[vault] exclude`, or a member `ignore` match.
    /// Readers and writers outside the walk use this to honour the same
    /// excludes.
    pub fn is_skipped(&self, path: &str) -> bool {
        matches!(self.place(path), Place::Skipped)
    }

    pub(crate) fn place(&self, path: &str) -> Place {
        let hidden = path.split('/').any(|s| s.starts_with('.'));
        let templates = path
            .strip_prefix(&self.templates_dir)
            .is_some_and(|r| r.starts_with('/'));
        let excluded = self
            .walk_skip
            .matched_path_or_any_parents(path, false)
            .is_ignore();
        if hidden || templates || excluded {
            return Place::Skipped;
        }
        if self.docs.is_match(path) {
            return Place::Doc;
        }
        let (rest, archived) = match &self.archive {
            Some(a) => match path.strip_prefix(&a.prefix) {
                Some(rest) => (rest, true),
                None => (path, false),
            },
            None => (path, false),
        };
        let prefix = &path[..path.len() - rest.len()];
        for kind in &self.kinds {
            let Some(claim) = kind.claim(rest) else {
                continue;
            };
            let (unit_path, entry, role) = match (claim.inner, &kind.entry) {
                (Some(inner), Some(entry)) => {
                    if kind
                        .members
                        .as_ref()
                        .is_some_and(|m| m.ignore_set.is_match(inner))
                    {
                        return Place::Skipped;
                    }
                    let role = if inner == entry {
                        Role::Entry
                    } else {
                        Role::Member
                    };
                    let unit = format!("{prefix}{}", claim.unit);
                    (unit.clone(), format!("{unit}/{entry}"), role)
                }
                _ => (path.to_owned(), path.to_owned(), Role::Entry),
            };
            return Place::Unit(Classification {
                kind: kind.name.clone(),
                id: claim.id,
                unit_path,
                entry,
                role,
                archived,
                bindings: claim.bindings,
            });
        }
        Place::Unclassified
    }

    /// The kind, unit and role of a vault-relative path; `None` for hidden
    /// paths, docs, ignored members and paths no kind matches.
    pub fn classify(&self, path: &str) -> Option<Classification> {
        match self.place(path) {
            Place::Unit(c) => Some(c),
            _ => None,
        }
    }

    /// The unit `path` belongs to, as its entry file classifies.
    pub fn owner(&self, path: &str) -> Option<Classification> {
        let c = self.classify(path)?;
        match c.role {
            Role::Entry => Some(c),
            Role::Member => self.classify(&c.entry),
        }
    }

    /// A filter for the kind's entries (and members, `with_members`). The
    /// globs are a superset of the kind: callers that need exactness check
    /// each hit with `classify`. `None` for an unknown kind, or for
    /// `Scope::Archived` without an `[archive]` table (an empty filter would
    /// match everything).
    pub fn kind_filter(&self, kind: &str, scope: Scope, with_members: bool) -> Option<Filter> {
        let kind = self.kind(kind)?;
        let mut live = Vec::new();
        let mut ignored = Vec::new();
        if let Some(file) = &kind.file {
            live.push(file.glob());
        }
        if let (Some(dir), Some(entry)) = (&kind.dir, &kind.entry) {
            let dir = dir.glob();
            if with_members {
                live.push(format!("{dir}/**"));
                for i in kind.members.iter().flat_map(|m| &m.ignore) {
                    ignored.push(format!("{dir}/{i}"));
                }
            } else {
                live.push(format!("{dir}/{entry}"));
            }
        }
        let prefix = self.archive.as_ref().map(|a| a.prefix.as_str());
        if scope == Scope::Archived && prefix.is_none() {
            return None;
        }
        let mirrored = |globs: &[String]| -> Vec<String> {
            prefix.map_or_else(Vec::new, |p| {
                globs.iter().map(|g| format!("{p}{g}")).collect()
            })
        };
        let mut not_path = self.docs_globs.clone();
        let path = match scope {
            Scope::Live => {
                not_path.extend(prefix.map(|p| format!("{p}**")));
                live.clone()
            }
            Scope::Archived => mirrored(&live),
            Scope::Both => [live.clone(), mirrored(&live)].concat(),
        };
        not_path.extend(match scope {
            Scope::Live => ignored,
            Scope::Archived => mirrored(&ignored),
            Scope::Both => [mirrored(&ignored), ignored].concat(),
        });
        Some(Filter {
            path,
            not_path,
            ..Filter::default()
        })
    }

    /// `kind_filter` for entries whose state is in `group`. `None` when
    /// the kind is unknown or has no state.
    pub fn state_filter(&self, kind: &str, group: Group, scope: Scope) -> Option<Filter> {
        let state = self.kind(kind)?.state.as_ref()?;
        let mut filter = self.kind_filter(kind, scope, false)?;
        filter.where_.push(Where {
            key: state.field.clone(),
            op: Op::In,
            value: state.values(group).into(),
        });
        Some(filter)
    }

    /// The placeholder bound by the last segment of the directory `dir`
    /// in some kind's `file` or `dir` pattern (`mm` for a month directory),
    /// for labels such as month names in navigation.
    pub fn segment_placeholder(&self, dir: &str) -> Option<&str> {
        let dir = self
            .archive
            .as_ref()
            .and_then(|a| dir.strip_prefix(&a.prefix))
            .unwrap_or(dir);
        self.kinds
            .iter()
            .flat_map(|k| k.file.iter().chain(&k.dir))
            .find_map(|p| p.segment_placeholder(dir))
    }

    /// Gitignore-style globs for `Vault::walk` that keep `[vault] exclude`,
    /// member `ignore` matches and the templates directory out of the walk,
    /// so they are never read.
    pub fn exclude(&self) -> Vec<String> {
        let mut out = vec![format!("/{}/", self.templates_dir)];
        // Anchored, so gitignore reads them as the root-relative globs `place` matches.
        out.extend(self.excluded.iter().map(|g| format!("/{g}")));
        let prefixes = std::iter::once("").chain(self.archive.iter().map(|a| a.prefix.as_str()));
        for prefix in prefixes {
            for kind in &self.kinds {
                let (Some(dir), Some(members)) = (&kind.dir, &kind.members) else {
                    continue;
                };
                for i in &members.ignore {
                    out.push(format!("/{prefix}{}/{i}", dir.glob()));
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::*;

    pub(crate) const DEF: &str = r#"
version = 1
[vault]
docs = ["README.md", "AGENTS.md", "*/AGENTS.md"]
[placeholders]
handle = ["know-{n}", "{yyyy}-{mm}-{dd}"]
[archive]
prefix = "archive/"
[kinds.project]
file = "projects/{slug}.md"
dir = "projects/{slug}"
entry = "index.md"
[kinds.project.fields]
status = { type = "enum", values = ["active", "paused", "done"] }
[kinds.project.state]
field = "status"
active = ["active"]
inactive = ["paused"]
done = ["done"]
[kinds.ticket]
dir = "tickets/{handle}_{slug}"
entry = "TICKET.md"
[kinds.ticket.members]
ignore = ["artifacts/**"]
[kinds.reference]
file = "reference/{path}.md"
[kinds.journal]
file = "journal/{yyyy}/{mm}/{yyyy}-{mm}-{dd}.md"
"#;

    fn fw() -> Framework {
        Framework::from_source(DEF, BTreeMap::new()).unwrap()
    }

    fn short(path: &str) -> Option<(String, String, Role, bool)> {
        fw().classify(path)
            .map(|c| (c.kind, c.id, c.role, c.archived))
    }

    fn unit(
        kind: &str,
        id: &str,
        role: Role,
        archived: bool,
    ) -> Option<(String, String, Role, bool)> {
        Some((kind.to_owned(), id.to_owned(), role, archived))
    }

    #[test]
    fn classifies_the_plan_table() {
        use Role::{Entry, Member};
        assert_eq!(short("projects/x.md"), unit("project", "x", Entry, false));
        assert_eq!(
            short("projects/x/index.md"),
            unit("project", "x", Entry, false)
        );
        assert_eq!(
            short("projects/x/ci/index.md"),
            unit("project", "x", Member, false)
        );
        assert_eq!(
            short("projects/x/tool.py"),
            unit("project", "x", Member, false)
        );
        assert_eq!(
            short("tickets/know-4_some-work/TICKET.md"),
            unit("ticket", "know-4_some-work", Entry, false)
        );
        assert_eq!(
            short("tickets/2026-11-26_w/steps/01-a.md"),
            unit("ticket", "2026-11-26_w", Member, false)
        );
        assert_eq!(short("tickets/2026-11-26_w/artifacts/a/b.md"), None);
        assert_eq!(short("tickets/AGENTS.md"), None);
        assert_eq!(short("AGENTS.md"), None);
        assert_eq!(
            short("archive/tickets/2026-01-01_old/TICKET.md"),
            unit("ticket", "2026-01-01_old", Entry, true)
        );
        assert_eq!(
            short("archive/projects/x.md"),
            unit("project", "x", Entry, true)
        );
        assert_eq!(
            short("reference/topic/x.md"),
            unit("reference", "topic/x", Entry, false)
        );
        assert_eq!(
            short("journal/2026/05/2026-05-09.md"),
            unit("journal", "2026-05-09", Entry, false)
        );
        assert_eq!(short("journal/2026/05/2026-06-09.md"), None);
        assert_eq!(short(".kb/templates/x.md"), None);
        assert_eq!(short("inbox/loose.md"), None);
    }

    #[test]
    fn member_paths_and_owner() {
        let fw = fw();
        let c = fw.classify("archive/tickets/know-1_a/LOG.md").unwrap();
        assert_eq!(c.unit_path, "archive/tickets/know-1_a");
        assert_eq!(c.entry, "archive/tickets/know-1_a/TICKET.md");
        assert_eq!(c.bindings["n"], "1");
        let owner = fw.owner("projects/x/notes.md").unwrap();
        assert_eq!(
            (owner.role, owner.entry.as_str()),
            (Role::Entry, "projects/x/index.md")
        );
    }

    #[test]
    fn path_ids_start_at_the_first_placeholder() {
        let def = "version = 1\n[kinds.r]\nfile = \"reference/{path}/{slug}.md\"\n[kinds.l]\nfile = \"log/{path}-{yyyy}.md\"\n[kinds.d]\ndir = \"docs/{path}\"\nentry = \"index.md\"\n";
        let fw = Framework::from_source(def, BTreeMap::new()).unwrap();
        let id = |p: &str| fw.classify(p).map(|c| c.id);
        assert_eq!(id("reference/a/x.md").as_deref(), Some("a/x"));
        assert_eq!(id("reference/a/y.md").as_deref(), Some("a/y"));
        assert_eq!(id("log/a/b-2025.md").as_deref(), Some("a/b-2025"));
        assert_eq!(id("log/a/b-2026.md").as_deref(), Some("a/b-2026"));
        assert_eq!(id("docs/a/b/notes.md").as_deref(), Some("a"));
    }

    #[test]
    fn archived_scope_needs_an_archive() {
        let def = "version = 1\n[kinds.note]\nfile = \"notes/{slug}.md\"\n";
        let fw = Framework::from_source(def, BTreeMap::new()).unwrap();
        assert!(fw.kind_filter("note", Scope::Archived, false).is_none());
        assert_eq!(
            fw.kind_filter("note", Scope::Both, false).unwrap().path,
            ["notes/*.md"]
        );
    }

    #[test]
    fn month_segments() {
        let fw = fw();
        assert_eq!(fw.segment_placeholder("journal/2026/05"), Some("mm"));
        assert_eq!(fw.segment_placeholder("archive/journal/2026"), Some("yyyy"));
        assert_eq!(fw.segment_placeholder("projects/x"), Some("slug"));
        assert_eq!(fw.segment_placeholder("journal"), None);
    }

    #[test]
    fn filters() {
        let fw = fw();
        let f = fw
            .state_filter("project", Group::Active, Scope::Live)
            .unwrap();
        assert_eq!(
            serde_json::to_value(&f).unwrap(),
            json!({
                "path": ["projects/*.md", "projects/*/index.md"],
                "not_path": ["README.md", "AGENTS.md", "*/AGENTS.md", "archive/**"],
                "where": [{"key": "status", "op": "in", "value": ["active"]}]
            })
        );
        let f = fw.kind_filter("ticket", Scope::Both, true).unwrap();
        assert_eq!(f.path, ["tickets/*_*/**", "archive/tickets/*_*/**"]);
        assert_eq!(
            &f.not_path[3..],
            [
                "archive/tickets/*_*/artifacts/**",
                "tickets/*_*/artifacts/**"
            ]
        );
        assert!(fw.kind_filter("nope", Scope::Live, false).is_none());
        assert!(
            fw.state_filter("ticket", Group::Active, Scope::Live)
                .is_none()
        );
        assert_eq!(
            fw.exclude(),
            [
                "/.kb/templates/",
                "/tickets/*_*/artifacts/**",
                "/archive/tickets/*_*/artifacts/**"
            ]
        );
    }

    #[test]
    fn vault_exclude_skips_paths_and_reaches_the_walk() {
        let src = DEF.replace(
            "[vault]\n",
            "[vault]\nexclude = [\"private/**\", \"**/*secret*/**\"]\n",
        );
        let fw = Framework::from_source(&src, BTreeMap::new()).unwrap();
        assert!(matches!(fw.place("private/a.md"), Place::Skipped));
        assert!(matches!(
            fw.place("tickets/2026-01-01_my-secret-x/TICKET.md"),
            Place::Skipped
        ));
        assert!(fw.classify("reference/secret.md").is_some());
        assert_eq!(fw.exclude()[1..3], ["/private/**", "/**/*secret*/**"]);
        let bad = DEF.replace("[vault]\n", "[vault]\nexclude = [\"../x\"]\n");
        assert!(Framework::from_source(&bad, BTreeMap::new()).is_err());
    }
}
