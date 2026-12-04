//! `sklad check` rules (plan 12 §4).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use sklad_core::{Document, LinkKind, Unresolved, VaultIndex, resolve};

use crate::Framework;
use crate::classify::{Classification, Place, Role};
use crate::def::{Condition, DefError, Extra, Group};
use crate::field::{FieldDef, FieldType, is_empty};
use crate::policy::{Category, PolicySeverity};
use crate::tasks::{Issue, Key};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Warn,
    Error,
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Violation {
    pub path: String,
    /// 1-based; `None` for the whole file.
    pub line: Option<usize>,
    pub rule: String,
    pub severity: Severity,
    pub message: String,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(f, "{}:{line}: ", self.path)?,
            None => write!(f, "{}: ", self.path)?,
        }
        write!(f, "{} {} {}", self.severity, self.rule, self.message)
    }
}

impl From<&DefError> for Violation {
    fn from(e: &DefError) -> Self {
        Self {
            path: e.file.clone(),
            line: e.line,
            rule: "def.invalid".to_owned(),
            severity: Severity::Error,
            message: e.message.clone(),
        }
    }
}

const RULES: [&str; 21] = [
    "def.invalid",
    "fm.parse",
    "fm.required",
    "fm.type",
    "fm.ref",
    "fm.unknown",
    "place.unclassified",
    "place.archived_state",
    "place.done_outside",
    "place.both_forms",
    "dir.entry_missing",
    "dir.member",
    "section.required",
    "link.broken",
    "link.anchor",
    "link.ambiguous",
    "link.noncanonical",
    "task.token",
    "task.alias",
    "task.done_date",
    "conventions.stale",
];

/// A rule name `[check] severity` may override.
pub(crate) fn is_rule(name: &str) -> bool {
    RULES.contains(&name)
        || name
            .strip_prefix("policy.")
            .is_some_and(|c| Category::ALL.iter().any(|k| k.as_str() == c))
}

pub(crate) struct Out<'a> {
    path: &'a str,
    list: &'a mut Vec<Violation>,
}

impl<'a> Out<'a> {
    #[cfg(test)]
    pub(crate) fn new(path: &'a str, list: &'a mut Vec<Violation>) -> Self {
        Self { path, list }
    }

    fn push(&mut self, line: Option<usize>, rule: &str, severity: Severity, message: String) {
        self.list.push(Violation {
            path: self.path.to_owned(),
            line,
            rule: rule.to_owned(),
            severity,
            message,
        });
    }
}

impl Framework {
    /// Runs every rule over a walked vault: `docs` are the parsed markdown
    /// files, `files` every file path (markdown or not). Sorted by path,
    /// then line. Callers that check a subset filter the result by path;
    /// vault-wide rules (refs, links, both forms) need the whole vault.
    pub fn check(&self, docs: &[Document], files: &[String]) -> Vec<Violation> {
        let mut list = Vec::new();
        let index = VaultIndex::new(files.iter().map(String::as_str));
        let by_path: HashMap<&str, &Document> = docs.iter().map(|d| (d.path.as_str(), d)).collect();

        let places = self.places(files);
        let ids = unit_ids(&places);
        // Directory units: unit path → (kind, has an entry file).
        let mut dirs: BTreeMap<&str, (&str, bool)> = BTreeMap::new();
        for (path, place) in &places {
            let mut out = Out {
                path,
                list: &mut list,
            };
            match place {
                Place::Unclassified if path.ends_with(".md") => out.push(
                    None,
                    "place.unclassified",
                    Severity::Warn,
                    "matches no kind".to_owned(),
                ),
                Place::Unit(c) => {
                    if c.unit_path != c.entry {
                        let unit = dirs.entry(&c.unit_path).or_insert((&c.kind, false));
                        unit.1 |= c.role == Role::Entry;
                    }
                    self.check_unit_file(c, &index, &mut out);
                }
                _ => {}
            }
        }
        for (unit, (kind, has_entry)) in dirs {
            let entry = self
                .kind(kind)
                .and_then(|k| k.entry.as_deref())
                .unwrap_or("");
            if !has_entry {
                list.push(Violation {
                    path: unit.to_owned(),
                    line: None,
                    rule: "dir.entry_missing".to_owned(),
                    severity: Severity::Error,
                    message: format!("{kind} directory has no {entry}"),
                });
            }
        }

        for doc in docs {
            let c = match self.place(&doc.path) {
                Place::Skipped => continue,
                Place::Unit(c) => Some(c),
                Place::Doc | Place::Unclassified => None,
            };
            let mut out = Out {
                path: &doc.path,
                list: &mut list,
            };
            self.check_doc(doc, c.as_ref(), Some(&ids), &mut out);
            self.check_links(doc, &index, &by_path, &mut out);
            if let Some(conv) = &self.conventions
                && conv.agents_file == doc.path
            {
                self.check_conventions(doc, &mut out);
            }
        }
        for v in &mut list {
            if let Some(s) = self.severity.get(&v.rule) {
                v.severity = *s;
            }
        }
        list.sort_by(|a, b| (&a.path, a.line, &a.rule).cmp(&(&b.path, b.line, &b.rule)));
        list
    }

    /// Rules on one file's place: member patterns and both unit forms.
    fn check_unit_file(&self, c: &Classification, index: &VaultIndex, out: &mut Out) {
        let Some(kind) = self.kind(&c.kind) else {
            return;
        };
        if c.role == Role::Member
            && let Some(members) = kind.members.as_ref().filter(|m| m.strict)
        {
            let rel = &out.path[c.unit_path.len() + 1..];
            if !members.files.iter().any(|p| p.matches(rel).is_some()) {
                out.push(
                    None,
                    "dir.member",
                    Severity::Warn,
                    format!("`{rel}` matches no member pattern of {}", kind.name),
                );
            }
        }
        if c.role == Role::Entry
            && c.unit_path == c.entry
            && let Some(dir) = &kind.dir
            && let Ok(dir) = dir.render(&mut c.bindings.clone())
        {
            let prefix = match (&self.archive, c.archived) {
                (Some(a), true) => a.prefix.as_str(),
                _ => "",
            };
            let dir = format!("{prefix}{dir}");
            if index.contains(&dir) {
                out.push(
                    None,
                    "place.both_forms",
                    Severity::Error,
                    format!("both {} and {dir}/ exist", c.unit_path),
                );
            }
        }
    }

    /// Rules that need only the document: frontmatter, placement by state,
    /// sections, tasks and the policy scan. `ids` (kind, id) enables
    /// `fm.ref`.
    fn check_doc(
        &self,
        doc: &Document,
        c: Option<&Classification>,
        ids: Option<&HashSet<(&str, &str)>>,
        out: &mut Out,
    ) {
        if let Some(e) = &doc.frontmatter_error {
            out.push(Some(e.line), "fm.parse", Severity::Error, e.message.clone());
        }
        if self.policy.include.is_match(&doc.path) {
            for hit in self.policy.scan(&doc.raw) {
                let severity = match hit.severity {
                    PolicySeverity::Block => Severity::Error,
                    PolicySeverity::Warn => Severity::Warn,
                };
                out.push(
                    Some(hit.line),
                    &format!("policy.{}", hit.category.as_str()),
                    severity,
                    format!("{} match `{}`", hit.rule, hit.redacted),
                );
            }
        }
        let Some(c) = c else { return };
        let Some(kind) = self.kind(&c.kind) else {
            return;
        };
        self.check_tasks(doc, out);
        let schema = match c.role {
            Role::Entry => Some((kind.fields.as_slice(), kind.extra_fields)),
            Role::Member => kind
                .members
                .as_ref()
                .and_then(|m| m.fields.as_deref().map(|f| (f, m.extra_fields))),
        };
        if doc.path.ends_with(".md")
            && doc.frontmatter_error.is_none()
            && let Some((fields, extra)) = schema
        {
            check_fields(doc, fields, extra, ids, out);
        }
        if c.role != Role::Entry {
            return;
        }
        let group = kind.state.as_ref().and_then(|s| {
            let value = doc.frontmatter.get(&s.field)?.as_str()?;
            s.group(value)
        });
        if let Some(state) = &kind.state
            && doc
                .frontmatter
                .get(&state.field)
                .is_some_and(|v| v.is_string())
        {
            let line = Some(key_line(doc, &state.field));
            if c.archived && group != Some(Group::Done) {
                out.push(
                    line,
                    "place.archived_state",
                    Severity::Error,
                    format!(
                        "archived {} has a `{}` outside its done group",
                        kind.name, state.field
                    ),
                );
            }
            if let Some(archive) = &self.archive
                && !c.archived
                && group == Some(Group::Done)
            {
                out.push(
                    line,
                    "place.done_outside",
                    archive.done_outside,
                    format!("{} is done but not under {}", kind.name, archive.prefix),
                );
            }
        }
        for (heading, cond) in &kind.sections {
            let holds = match cond {
                Condition::Always => true,
                Condition::Active => group == Some(Group::Active),
                Condition::Inactive => group == Some(Group::Inactive),
                Condition::Done => group == Some(Group::Done),
            };
            let found = doc
                .sections
                .iter()
                .position(|s| s.trail.last().is_some_and(|t| t == heading));
            match found {
                None => out.push(
                    None,
                    "section.required",
                    Severity::Error,
                    format!("missing section `{heading}`"),
                ),
                Some(i) if holds && section_is_empty(doc, i) => out.push(
                    Some(doc.sections[i].line_start),
                    "section.required",
                    Severity::Error,
                    format!("section `{heading}` is empty"),
                ),
                Some(_) => {}
            }
        }
    }

    fn check_tasks(&self, doc: &Document, out: &mut Out) {
        let Some(def) = &self.tasks else { return };
        let done = def.field(Key::Done).map(|f| f.name.as_str());
        for task in self.parse_tasks(doc) {
            for issue in &task.issues {
                let (rule, severity, message) = match issue {
                    Issue::Alias(m) => ("task.alias", def.aliases, m),
                    Issue::Token(m) => ("task.token", Severity::Warn, m),
                };
                out.push(Some(task.line), rule, severity, message.clone());
            }
            if let Some(done) = done
                && def.done.contains(&task.state)
                && task.done.is_none()
            {
                out.push(
                    Some(task.line),
                    "task.done_date",
                    Severity::Info,
                    format!("`{}` task has no `{done}` date", task.state),
                );
            }
        }
    }

    fn check_links(
        &self,
        doc: &Document,
        index: &VaultIndex,
        by_path: &HashMap<&str, &Document>,
        out: &mut Out,
    ) {
        for link in &doc.links {
            let line = Some(link.line);
            match resolve(&doc.path, link, index) {
                Ok(r) => {
                    if let Some(anchor) = &r.anchor
                        && let Some(target) = by_path.get(r.path.as_str())
                        && target.section_for_anchor(anchor).is_none()
                    {
                        out.push(
                            line,
                            "link.anchor",
                            Severity::Warn,
                            format!("`{}`: no heading `{anchor}` in {}", link.raw, r.path),
                        );
                    }
                }
                Err(Unresolved::External) => continue,
                // Ignored members are never walked, so links into them can't be checked.
                Err(Unresolved::NotFound(p)) if matches!(self.place(&p), Place::Skipped) => {}
                Err(Unresolved::Ambiguous(c)) => out.push(
                    line,
                    "link.ambiguous",
                    Severity::Error,
                    format!("`{}` matches {}", link.raw, c.join(", ")),
                ),
                Err(e) => out.push(
                    line,
                    "link.broken",
                    Severity::Error,
                    format!("`{}`: {e}", link.raw),
                ),
            }
            let noncanonical = match link.kind {
                LinkKind::Wiki => true,
                LinkKind::FileRelative => !link.raw.starts_with('#'),
                _ => false,
            };
            if noncanonical {
                out.push(
                    line,
                    "link.noncanonical",
                    Severity::Info,
                    format!("`{}`: write a root-relative link", link.raw),
                );
            }
        }
    }

    pub(crate) fn check_conventions(&self, doc: &Document, out: &mut Out) {
        let expected = self.conventions_block(crate::conventions::line_ending(&doc.raw));
        let line = |at: usize| Some(1 + doc.raw[..at].matches('\n').count());
        match crate::conventions::find_block(&doc.raw) {
            Err(e) => out.push(
                Some(e.line),
                "conventions.stale",
                Severity::Error,
                e.to_string(),
            ),
            Ok(None) => out.push(
                None,
                "conventions.stale",
                Severity::Error,
                "no generated conventions block; run `sklad check --fix`".to_owned(),
            ),
            Ok(Some(range)) if doc.raw[range.clone()] != expected => out.push(
                line(range.start),
                "conventions.stale",
                Severity::Error,
                "the generated block differs from the definition; run `sklad check --fix`"
                    .to_owned(),
            ),
            Ok(Some(_)) => {}
        }
    }

    /// Document-local rules plus `fm.ref` for a file about to be written
    /// (`new_unit`); `files` are the vault's files.
    pub(crate) fn check_new(&self, doc: &Document, files: &[String]) -> Vec<Violation> {
        let places = self.places(files);
        let ids = unit_ids(&places);
        let mut list = Vec::new();
        let c = self.classify(&doc.path);
        let mut out = Out {
            path: &doc.path,
            list: &mut list,
        };
        self.check_doc(doc, c.as_ref(), Some(&ids), &mut out);
        list
    }

    fn places<'f>(&self, files: &'f [String]) -> Vec<(&'f str, Place)> {
        files.iter().map(|f| (f.as_str(), self.place(f))).collect()
    }
}

/// (kind, id) of every unit entry, archived ones included.
fn unit_ids<'p>(places: &'p [(&str, Place)]) -> HashSet<(&'p str, &'p str)> {
    places
        .iter()
        .filter_map(|(_, p)| match p {
            Place::Unit(c) if c.role == Role::Entry => Some((c.kind.as_str(), c.id.as_str())),
            _ => None,
        })
        .collect()
}

fn check_fields(
    doc: &Document,
    fields: &[FieldDef],
    extra: Extra,
    ids: Option<&HashSet<(&str, &str)>>,
    out: &mut Out,
) {
    for f in fields {
        let value = doc.frontmatter.get(&f.name);
        let line = Some(key_line(doc, &f.name));
        let Some(value) = value.filter(|v| !is_empty(Some(v))) else {
            if f.required {
                out.push(
                    line.filter(|_| doc.frontmatter.contains_key(&f.name)),
                    "fm.required",
                    Severity::Error,
                    format!("`{}` is required", f.name),
                );
            }
            continue;
        };
        if let Err(message) = f.validate(value) {
            out.push(line, "fm.type", Severity::Error, message);
        } else if f.ty == FieldType::Ref
            && let (Some(ids), Some(kind), Some(id)) = (ids, &f.kind, value.as_str())
            && !ids.contains(&(kind.as_str(), id))
        {
            out.push(
                line,
                "fm.ref",
                Severity::Error,
                format!("`{}` names no {kind} unit", f.name),
            );
        }
    }
    if extra == Extra::Warn {
        for key in doc.frontmatter.keys() {
            if !fields.iter().any(|f| &f.name == key) {
                out.push(
                    Some(key_line(doc, key)),
                    "fm.unknown",
                    Severity::Warn,
                    format!("`{key}` is not in the schema"),
                );
            }
        }
    }
}

/// The frontmatter line holding `key`, else 1.
fn key_line(doc: &Document, key: &str) -> usize {
    doc.raw
        .lines()
        .enumerate()
        .skip(1)
        .take_while(|(_, l)| l.trim_end() != "---")
        .find(|(_, l)| {
            [key.to_owned(), format!("\"{key}\""), format!("'{key}'")]
                .iter()
                .any(|k| {
                    l.strip_prefix(k.as_str())
                        .is_some_and(|r| r.trim_start().starts_with(':'))
                })
        })
        .map_or(1, |(i, _)| i + 1)
}

/// A section is empty when neither it nor its subsections hold text.
fn section_is_empty(doc: &Document, i: usize) -> bool {
    let level = doc.sections[i].level;
    std::iter::once(&doc.sections[i])
        .chain(doc.sections[i + 1..].iter().take_while(|s| s.level > level))
        .all(|s| s.blocks.is_empty())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn definition_overrides_rule_severity() {
        let def = "version = 1\n[check]\nseverity = { \"place.unclassified\" = \"error\" }\n[kinds.note]\nfile = \"notes/{slug}.md\"\n";
        let fw = Framework::from_source(def, BTreeMap::new()).unwrap();
        let doc = Document::parse("loose.md", b"text\n").unwrap();
        let got = fw.check(&[doc], &["loose.md".to_owned()]);
        assert_eq!(got.len(), 1);
        assert_eq!(
            (got[0].rule.as_str(), got[0].severity),
            ("place.unclassified", Severity::Error)
        );
        assert_eq!(
            got[0].to_string(),
            "loose.md: error place.unclassified matches no kind"
        );
    }

    #[test]
    fn done_date_follows_the_done_states() {
        let def = |done: &str| {
            format!(
                "version = 1\n[kinds.note]\nfile = \"{{slug}}.md\"\n[tasks]\nmarkers = {{ \" \" = \"open\", \"x\" = \"closed\" }}\nopen = [\"open\"]\n{done}\n[tasks.fields]\ndone = {{ type = \"date\", syntax = [\"@done({{}})\"] }}\n"
            )
        };
        let doc = Document::parse("n.md", b"- [x] a\n- [x] b @done(2026-01-01)\n").unwrap();
        let rules = |fw: Framework| -> Vec<(Option<usize>, String)> {
            fw.check(std::slice::from_ref(&doc), &["n.md".to_owned()])
                .into_iter()
                .map(|v| (v.line, v.rule))
                .collect()
        };
        let named = Framework::from_source(&def("done = [\"closed\"]"), BTreeMap::new()).unwrap();
        assert_eq!(rules(named), [(Some(1), "task.done_date".to_owned())]);
        let unnamed = Framework::from_source(&def(""), BTreeMap::new()).unwrap();
        assert!(rules(unnamed).is_empty());
    }
}
