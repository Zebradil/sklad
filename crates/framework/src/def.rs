//! Loading and validating `.kb/framework.toml` (plan 12 §1).

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::marker::PhantomData;
use std::path::Path;

use globset::{Glob, GlobBuilder, GlobSet, GlobSetBuilder};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use regex::Regex;
use serde::de::{Deserializer, MapAccess, Visitor};
use serde::{Deserialize, Serialize};

use crate::check::{Severity, is_rule};
use crate::field::{FieldDef, FieldType};
use crate::pattern::{Pattern, builtin};
use crate::policy::{Category, Policy, PolicySeverity};
use crate::tasks::{RawTasks, TasksDef};

/// Where the definition lives, relative to the vault root.
pub const DEFINITION: &str = ".kb/framework.toml";

/// One problem in the definition (`def.invalid`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub struct DefError {
    pub file: String,
    /// 1-based, when the problem could be located.
    pub line: Option<usize>,
    pub message: String,
}

impl fmt::Display for DefError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(f, "{}:{line}: {}", self.file, self.message),
            None => write!(f, "{}: {}", self.file, self.message),
        }
    }
}

/// The definition failed to load. Lists every problem found.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", .errors.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"))]
pub struct LoadError {
    pub errors: Vec<DefError>,
}

/// `extra_fields`: what to do with frontmatter keys the schema doesn't list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Extra {
    #[default]
    Warn,
    Allow,
}

/// A state group (mechanism M5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Group {
    Active,
    Inactive,
    Done,
}

/// When a required section must be non-empty (mechanism M6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Condition {
    Always,
    Active,
    Inactive,
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Form {
    File,
    Dir,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Nav {
    #[serde(default)]
    pub open: bool,
    #[serde(default)]
    pub home: bool,
}

#[derive(Debug, Clone)]
pub struct StateDef {
    pub field: String,
    /// In rank order.
    pub active: Vec<String>,
    pub inactive: Vec<String>,
    pub done: Vec<String>,
}

impl StateDef {
    pub fn group(&self, value: &str) -> Option<Group> {
        let has = |list: &[String]| list.iter().any(|v| v == value);
        if has(&self.active) {
            Some(Group::Active)
        } else if has(&self.inactive) {
            Some(Group::Inactive)
        } else if has(&self.done) {
            Some(Group::Done)
        } else {
            None
        }
    }

    pub fn values(&self, group: Group) -> &[String] {
        match group {
            Group::Active => &self.active,
            Group::Inactive => &self.inactive,
            Group::Done => &self.done,
        }
    }
}

/// Files inside a directory unit (mechanism M3).
#[derive(Debug, Clone)]
pub struct MembersDef {
    /// A file matching no pattern in `files` is a `dir.member` warning.
    pub strict: bool,
    /// Relative to the unit directory.
    pub files: Vec<Pattern>,
    /// Globs relative to the unit directory; matching files are never read.
    pub ignore: Vec<String>,
    pub(crate) ignore_set: GlobSet,
    /// Schema for markdown members; `None` leaves their frontmatter unchecked.
    pub fields: Option<Vec<FieldDef>>,
    pub extra_fields: Extra,
}

/// One kind from `[kinds.<name>]`.
#[derive(Debug, Clone)]
pub struct KindDef {
    pub name: String,
    pub label: String,
    pub description: String,
    pub file: Option<Pattern>,
    pub dir: Option<Pattern>,
    pub entry: Option<String>,
    /// The form `sklad new` creates.
    pub new_form: Form,
    /// `sklad new` returns the existing unit instead of failing.
    pub unique: bool,
    pub template: Option<String>,
    pub guide: Option<String>,
    /// The `next.summary` heading: makes the kind a work item for `next`.
    pub next: Option<String>,
    pub nav: Nav,
    pub fields: Vec<FieldDef>,
    pub extra_fields: Extra,
    pub state: Option<StateDef>,
    /// Heading → condition, in definition order.
    pub sections: Vec<(String, Condition)>,
    pub members: Option<MembersDef>,
}

impl KindDef {
    pub fn field(&self, name: &str) -> Option<&FieldDef> {
        self.fields.iter().find(|f| f.name == name)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Archive {
    pub prefix: String,
    pub done_outside: Severity,
}

#[derive(Debug, Clone)]
pub(crate) struct ConventionsDef {
    pub agents_file: String,
    pub mcp_include: Vec<String>,
}

/// A `[templates.<name>]` entry: a template not tied to a kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandaloneTemplate {
    pub name: String,
    pub description: Option<String>,
}

/// A loaded, validated definition.
#[derive(Debug, Clone)]
pub struct Framework {
    pub(crate) kinds: Vec<KindDef>,
    pub(crate) docs: GlobSet,
    pub(crate) docs_globs: Vec<String>,
    /// `[vault] exclude`, as written and compiled.
    pub(crate) excluded: Vec<String>,
    /// `exclude()` compiled the way `Vault::walk` compiles it, so a path
    /// counts as skipped exactly when the walk would skip it.
    pub(crate) walk_skip: Gitignore,
    pub(crate) templates_dir: String,
    pub(crate) templates: BTreeMap<String, String>,
    pub(crate) standalone: Vec<StandaloneTemplate>,
    pub(crate) archive: Option<Archive>,
    pub(crate) conventions: Option<ConventionsDef>,
    pub(crate) policy: Policy,
    pub(crate) tasks: Option<TasksDef>,
    /// `[check] severity`: per-rule overrides.
    pub(crate) severity: BTreeMap<String, Severity>,
}

impl Framework {
    /// Reads `<vault>/.kb/framework.toml` and the templates directory it
    /// names, validates both, and compiles the patterns.
    pub fn load(vault: &Path) -> Result<Self, LoadError> {
        let fail = |line: Option<usize>, message: String| LoadError {
            errors: vec![DefError {
                file: DEFINITION.to_owned(),
                line,
                message,
            }],
        };
        let source = std::fs::read_to_string(vault.join(DEFINITION))
            .map_err(|e| fail(None, format!("cannot read: {e}")))?;
        let raw = parse(&source)?;
        let dir = raw.vault.templates.as_deref().unwrap_or(".kb/templates");
        let templates = read_templates(&vault.join(dir)).map_err(|e| fail(None, e))?;
        compile(raw, &source, templates)
    }

    /// Like `load`, from the definition text and the templates by name.
    pub fn from_source(
        source: &str,
        templates: BTreeMap<String, String>,
    ) -> Result<Self, LoadError> {
        let raw = parse(source)?;
        compile(raw, source, templates)
    }

    /// The kinds, in definition order (classification precedence).
    pub fn kinds(&self) -> &[KindDef] {
        &self.kinds
    }

    pub fn kind(&self, name: &str) -> Option<&KindDef> {
        self.kinds.iter().find(|k| k.name == name)
    }

    /// `[conventions] agents_file`: where the generated block lives.
    pub fn agents_file(&self) -> Option<&str> {
        self.conventions.as_ref().map(|c| c.agents_file.as_str())
    }

    /// `[archive] prefix`, as written (with its trailing `/`).
    pub fn archive_prefix(&self) -> Option<&str> {
        self.archive.as_ref().map(|a| a.prefix.as_str())
    }

    /// `[vault] templates`: the templates directory, vault-relative.
    pub fn templates_dir(&self) -> &str {
        &self.templates_dir
    }

    /// `[tasks] open`: the open task states; the first is "not started".
    pub fn task_open_states(&self) -> &[String] {
        self.tasks.as_ref().map_or(&[], |t| t.open.as_slice())
    }

    /// `[tasks] done`: the states that close a task with its done date.
    pub fn task_done_states(&self) -> &[String] {
        self.tasks.as_ref().map_or(&[], |t| t.done.as_slice())
    }

    /// The values of the task priority field, highest first.
    pub fn task_priorities(&self) -> &[String] {
        self.tasks.as_ref().map_or(&[], |t| t.priorities())
    }

    /// The `[policy]` scan of `content`, the file at `path`: empty when
    /// `[policy] include` does not cover `path`. Allowlist and severities
    /// apply; `sklad check` reports the same hits as `policy.<category>`.
    pub fn policy_scan(&self, path: &str, content: &str) -> Vec<crate::PolicyHit> {
        if self.policy.include.is_match(path) {
            self.policy.scan(content)
        } else {
            Vec::new()
        }
    }

    /// The `[policy]` scan of `content` whatever its path: `include` only
    /// narrows what `sklad check` reports, while a server write is always
    /// scanned. Allowlist and severities apply.
    pub fn policy_scan_any(&self, content: &str) -> Vec<crate::PolicyHit> {
        self.policy.scan(content)
    }

    /// The `[templates.<name>]` entries, in definition order.
    pub fn standalone_templates(&self) -> &[StandaloneTemplate] {
        &self.standalone
    }
}

fn parse(source: &str) -> Result<RawDef, LoadError> {
    toml::from_str(source).map_err(|e| LoadError {
        errors: vec![DefError {
            file: DEFINITION.to_owned(),
            line: e
                .span()
                .map(|s| 1 + source.bytes().take(s.start).filter(|b| *b == b'\n').count()),
            message: e.message().to_owned(),
        }],
    })
}

fn read_templates(dir: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    };
    for entry in entries {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().is_none_or(|e| e != "md") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        out.insert(stem.to_owned(), text);
    }
    Ok(out)
}

/// A TOML table read in document order.
#[derive(Debug)]
pub(crate) struct Ordered<T>(pub Vec<(String, T)>);

impl<T> Default for Ordered<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Ordered<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
            type Value = Ordered<T>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a table")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    out.push(entry);
                }
                Ok(Ordered(out))
            }
        }
        deserializer.deserialize_map(V(PhantomData))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawDef {
    version: u32,
    #[serde(default)]
    vault: RawVault,
    #[serde(default)]
    placeholders: BTreeMap<String, Vec<String>>,
    archive: Option<RawArchive>,
    conventions: Option<RawConventions>,
    #[serde(default)]
    policy: RawPolicy,
    #[serde(default)]
    check: RawCheck,
    #[serde(default)]
    kinds: Ordered<RawKind>,
    #[serde(default)]
    templates: Ordered<RawStandalone>,
    tasks: Option<RawTasks>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawVault {
    #[serde(default)]
    docs: Vec<String>,
    templates: Option<String>,
    /// Paths never read by any component, such as private directories.
    #[serde(default)]
    exclude: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawArchive {
    prefix: String,
    #[serde(default = "info")]
    done_outside: Severity,
}

fn info() -> Severity {
    Severity::Info
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConventions {
    agents_file: String,
    #[serde(default)]
    mcp_include: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawPolicy {
    #[serde(default)]
    include: Vec<String>,
    #[serde(default)]
    allowlist: Vec<String>,
    #[serde(default)]
    severity: HashMap<Category, PolicySeverity>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawCheck {
    #[serde(default)]
    severity: BTreeMap<String, Severity>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawKind {
    label: Option<String>,
    description: Option<String>,
    file: Option<String>,
    dir: Option<String>,
    entry: Option<String>,
    #[serde(default)]
    new: RawNew,
    template: Option<String>,
    guide: Option<String>,
    next: Option<RawNext>,
    #[serde(default)]
    nav: Nav,
    #[serde(default)]
    fields: Ordered<RawField>,
    #[serde(default)]
    extra_fields: Extra,
    state: Option<RawState>,
    #[serde(default)]
    sections: Ordered<Condition>,
    members: Option<RawMembers>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawNew {
    form: Option<Form>,
    #[serde(default)]
    unique: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNext {
    summary: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawField {
    #[serde(rename = "type")]
    ty: FieldType,
    #[serde(default)]
    values: Vec<String>,
    pattern: Option<String>,
    #[serde(default)]
    required: bool,
    default: Option<String>,
    kind: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawState {
    field: String,
    #[serde(default)]
    active: Vec<String>,
    #[serde(default)]
    inactive: Vec<String>,
    #[serde(default)]
    done: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMembers {
    #[serde(default)]
    strict: bool,
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    ignore: Vec<String>,
    fields: Option<Ordered<RawField>>,
    #[serde(default)]
    extra_fields: Extra,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStandalone {
    description: Option<String>,
}

/// Collects validation errors, located through the TOML spans of the key
/// path they concern.
pub(crate) struct Ctx<'a> {
    source: &'a str,
    doc: Option<toml_edit::Document<&'a str>>,
    errors: Vec<DefError>,
}

impl<'a> Ctx<'a> {
    pub(crate) fn new(source: &'a str) -> Self {
        Self {
            source,
            doc: toml_edit::Document::parse(source).ok(),
            errors: Vec::new(),
        }
    }

    /// The line of the deepest key of `path` present in the source, such
    /// as `["kinds", "ticket", "file"]`.
    fn line(&self, path: &[&str]) -> Option<usize> {
        let doc = self.doc.as_ref()?;
        let mut table: &dyn toml_edit::TableLike = doc.as_table();
        let mut at = None;
        for segment in path {
            let Some((key, item)) = table.get_key_value(segment) else {
                break;
            };
            at = key.span().or_else(|| item.span()).map(|s| s.start).or(at);
            match item.as_table_like() {
                Some(t) => table = t,
                None => break,
            }
        }
        at.map(|pos| {
            1 + self
                .source
                .bytes()
                .take(pos)
                .filter(|b| *b == b'\n')
                .count()
        })
    }

    /// Records `message` at the key path `at`.
    pub(crate) fn error(&mut self, at: &[&str], message: impl Into<String>) {
        self.errors.push(DefError {
            file: DEFINITION.to_owned(),
            line: self.line(at),
            message: message.into(),
        });
    }

    /// A vault-relative path or path pattern: not empty, no leading `/`,
    /// and no empty, `.` or `..` segment.
    pub(crate) fn rel_path(&mut self, at: &[&str], what: &str, value: &str) -> bool {
        let ok = !value.is_empty()
            && !value.starts_with('/')
            && value
                .split('/')
                .all(|s| !s.is_empty() && s != "." && s != "..");
        if !ok {
            self.error(
                at,
                format!("{what} `{value}` must be a relative path inside the vault"),
            );
        }
        ok
    }
}

#[cfg(test)]
pub(crate) fn tests_ctx() -> Ctx<'static> {
    Ctx::new("")
}

const GLOB_CHARS: [char; 7] = ['*', '?', '[', ']', '{', '}', '\\'];

pub(crate) fn glob(pattern: &str) -> Result<Glob, globset::Error> {
    GlobBuilder::new(pattern).literal_separator(true).build()
}

pub(crate) fn glob_set(ctx: &mut Ctx, globs: &[String], at: &[&str]) -> GlobSet {
    let mut builder = GlobSetBuilder::new();
    for g in globs {
        match glob(g) {
            Ok(g) => {
                builder.add(g);
            }
            Err(e) => ctx.error(at, format!("bad glob `{g}`: {e}")),
        }
    }
    builder.build().unwrap_or_else(|e| {
        ctx.error(at, e.to_string());
        GlobSet::empty()
    })
}

fn compile(
    raw: RawDef,
    source: &str,
    templates: BTreeMap<String, String>,
) -> Result<Framework, LoadError> {
    let mut ctx = Ctx::new(source);
    if raw.version != 1 {
        ctx.error(&["version"], format!("unsupported version {}", raw.version));
    }
    for (name, alternatives) in &raw.placeholders {
        let at = ["placeholders", name.as_str()];
        if builtin(name).is_some() {
            ctx.error(
                &at,
                format!("placeholder {{{name}}} overrides a built-in one"),
            );
        }
        if alternatives.is_empty() {
            ctx.error(&at, format!("placeholder {{{name}}} has no alternatives"));
        }
        let mut earlier: Vec<Pattern> = Vec::new();
        for alt in alternatives {
            let Ok(p) = Pattern::compile(alt, &BTreeMap::new()) else {
                continue;
            };
            let samples = p.samples();
            if earlier
                .iter()
                .any(|e| samples.iter().all(|s| e.matches(s).is_some()))
            {
                ctx.error(
                    &at,
                    format!("alternative `{alt}` of {{{name}}} is never used: an earlier one matches its values"),
                );
            }
            earlier.push(p);
        }
    }
    if let Some(dir) = &raw.vault.templates {
        ctx.rel_path(&["vault", "templates"], "templates directory", dir);
    }
    let docs = glob_set(&mut ctx, &raw.vault.docs, &["vault", "docs"]);
    for g in &raw.vault.exclude {
        ctx.rel_path(&["vault", "exclude"], "exclude glob", g);
    }
    // Validation only: matching follows the walk's gitignore rules.
    glob_set(&mut ctx, &raw.vault.exclude, &["vault", "exclude"]);
    let names: Vec<&str> = raw.kinds.0.iter().map(|(n, _)| n.as_str()).collect();
    let mut kinds: Vec<KindDef> = Vec::new();
    for (name, kind) in &raw.kinds.0 {
        let Some(k) = compile_kind(&mut ctx, &raw.placeholders, &names, &templates, name, kind)
        else {
            continue;
        };
        let entry = k.entry.as_deref().unwrap_or_default();
        let samples: Vec<String> = k
            .file
            .iter()
            .flat_map(Pattern::samples)
            .chain(
                k.dir
                    .iter()
                    .flat_map(Pattern::samples)
                    .map(|d| format!("{d}/{entry}")),
            )
            .collect();
        if let Some(earlier) = kinds
            .iter()
            .find(|e| !samples.is_empty() && samples.iter().all(|s| e.claim(s).is_some()))
        {
            ctx.error(
                &["kinds", name],
                format!(
                    "kind `{name}` is shadowed: kind `{}` comes first and matches its paths",
                    earlier.name
                ),
            );
        }
        kinds.push(k);
    }
    for name in raw.placeholders.keys() {
        let used = kinds.iter().any(|k| {
            let defaults = k
                .fields
                .iter()
                .chain(k.members.iter().flat_map(|m| m.fields.iter().flatten()))
                .filter_map(|f| f.default_pattern.as_ref());
            k.file
                .iter()
                .chain(&k.dir)
                .chain(k.members.iter().flat_map(|m| &m.files))
                .chain(defaults)
                .any(|p| p.names().contains(name))
        });
        if !used {
            ctx.error(
                &["placeholders", name],
                format!("placeholder {{{name}}} is used by no pattern"),
            );
        }
    }
    for (name, _) in &raw.templates.0 {
        if !templates.contains_key(name) {
            ctx.error(
                &["templates", name],
                format!("template `{name}` has no file {name}.md in the templates directory"),
            );
        }
        if raw.kinds.0.iter().any(|(k, _)| k == name) {
            ctx.error(
                &["templates", name],
                format!("`{name}` is both a kind and a standalone template"),
            );
        }
    }
    let policy = Policy::new(
        &mut ctx,
        &raw.policy.include,
        &raw.policy.allowlist,
        raw.policy.severity,
    );
    let tasks = raw.tasks.map(|t| TasksDef::compile(&mut ctx, t));
    if let Some(a) = &raw.archive {
        ctx.rel_path(
            &["archive", "prefix"],
            "archive prefix",
            a.prefix.trim_end_matches('/'),
        );
        // Filters splice the prefix into globs; a literal folder name keeps
        // every such glob correct without escaping (`\` escapes on Unix only).
        if a.prefix.contains(GLOB_CHARS) {
            ctx.error(
                &["archive", "prefix"],
                format!(
                    "archive prefix `{}` must not contain glob characters (`*?[]{{}}\\`)",
                    a.prefix
                ),
            );
        }
    }
    if let Some(c) = &raw.conventions {
        ctx.rel_path(
            &["conventions", "agents_file"],
            "agents file",
            &c.agents_file,
        );
    }
    for rule in raw.check.severity.keys() {
        if !is_rule(rule) {
            ctx.error(
                &["check", "severity", rule],
                format!("unknown rule `{rule}`"),
            );
        }
    }
    if !ctx.errors.is_empty() {
        return Err(LoadError { errors: ctx.errors });
    }
    let mut fw = Framework {
        kinds,
        docs,
        docs_globs: raw.vault.docs,
        excluded: raw.vault.exclude,
        walk_skip: Gitignore::empty(),
        templates_dir: raw
            .vault
            .templates
            .unwrap_or_else(|| ".kb/templates".to_owned())
            .trim_end_matches('/')
            .to_owned(),
        templates,
        standalone: raw
            .templates
            .0
            .into_iter()
            .map(|(name, t)| StandaloneTemplate {
                name,
                description: t.description,
            })
            .collect(),
        archive: raw.archive.map(|a| Archive {
            prefix: format!("{}/", a.prefix.trim_end_matches('/')),
            done_outside: a.done_outside,
        }),
        conventions: raw.conventions.map(|c| ConventionsDef {
            agents_file: c.agents_file,
            mcp_include: c.mcp_include,
        }),
        policy,
        tasks,
        severity: raw.check.severity,
    };
    // As `Vault::walk` does: a bad line is dropped, a failed build matches
    // nothing.
    let mut builder = GitignoreBuilder::new("");
    for line in fw.exclude() {
        let _ = builder.add_line(None, &line);
    }
    fw.walk_skip = builder.build().unwrap_or_else(|_| Gitignore::empty());
    Ok(fw)
}

fn compile_kind(
    ctx: &mut Ctx,
    custom: &BTreeMap<String, Vec<String>>,
    kinds: &[&str],
    templates: &BTreeMap<String, String>,
    name: &str,
    raw: &RawKind,
) -> Option<KindDef> {
    let errors_before = ctx.errors.len();
    let pattern = |ctx: &mut Ctx, key: &str, src: &str| {
        let at = ["kinds", name, key];
        if !ctx.rel_path(&at, "pattern", src) {
            return None;
        }
        Pattern::compile(src, custom)
            .map_err(|e| ctx.error(&at, format!("kind `{name}`: {e}")))
            .ok()
    };
    let file = raw.file.as_deref().and_then(|s| pattern(ctx, "file", s));
    let dir = raw.dir.as_deref().and_then(|s| pattern(ctx, "dir", s));
    let at = |key: &'static str| ["kinds", name, key];
    if raw.file.is_none() && raw.dir.is_none() {
        ctx.error(
            &["kinds", name],
            format!("kind `{name}` needs `file` or `dir`"),
        );
    }
    match (&raw.dir, &raw.entry) {
        (Some(_), None) => ctx.error(&at("dir"), format!("kind `{name}`: `dir` needs `entry`")),
        (None, Some(_)) => ctx.error(&at("entry"), format!("kind `{name}`: `entry` needs `dir`")),
        (_, Some(entry))
            if entry.contains(['/', '\\']) || matches!(entry.as_str(), "" | "." | "..") =>
        {
            ctx.error(
                &at("entry"),
                format!("kind `{name}`: `entry` must be a file name"),
            )
        }
        _ => {}
    }
    let new_form = match (raw.new.form, raw.file.is_some()) {
        (Some(Form::File), false) => {
            ctx.error(
                &at("new"),
                format!("kind `{name}`: new.form = \"file\" without `file`"),
            );
            Form::File
        }
        (Some(Form::Dir), _) if raw.dir.is_none() => {
            ctx.error(
                &at("new"),
                format!("kind `{name}`: new.form = \"dir\" without `dir`"),
            );
            Form::Dir
        }
        (Some(form), _) => form,
        (None, true) => Form::File,
        (None, false) => Form::Dir,
    };
    if let Some(t) = &raw.template
        && !templates.contains_key(t)
    {
        ctx.error(
            &at("template"),
            format!("kind `{name}`: template `{t}` has no file {t}.md in the templates directory"),
        );
    }
    if let Some(g) = &raw.guide {
        ctx.rel_path(&at("guide"), "guide", g);
    }
    let fields = compile_fields(
        ctx,
        custom,
        kinds,
        &["kinds", name, "fields"],
        name,
        &raw.fields,
    );
    let state = raw.state.as_ref().map(|s| {
        let at = ["kinds", name, "state"];
        match fields.iter().find(|f| f.name == s.field) {
            Some(f) if f.ty == FieldType::Enum => {
                let all: Vec<&String> = s.active.iter().chain(&s.inactive).chain(&s.done).collect();
                for (i, v) in all.iter().enumerate() {
                    if !f.values.contains(v) {
                        ctx.error(
                            &at,
                            format!(
                                "kind `{name}`: state value `{v}` is not a value of `{}`",
                                f.name
                            ),
                        );
                    }
                    if all[..i].contains(v) {
                        ctx.error(
                            &at,
                            format!("kind `{name}`: state value `{v}` is in two groups"),
                        );
                    }
                }
            }
            _ => ctx.error(
                &[&at[..], &["field"]].concat(),
                format!(
                    "kind `{name}`: state field `{}` must be an enum field",
                    s.field
                ),
            ),
        }
        StateDef {
            field: s.field.clone(),
            active: s.active.clone(),
            inactive: s.inactive.clone(),
            done: s.done.clone(),
        }
    });
    for (heading, cond) in &raw.sections.0 {
        if *cond != Condition::Always && state.is_none() {
            ctx.error(
                &["kinds", name, "sections", heading],
                format!(
                    "kind `{name}`: section `{heading}` depends on a state, but the kind has none"
                ),
            );
        }
    }
    if raw.next.is_some() && state.is_none() {
        ctx.error(&at("next"), format!("kind `{name}`: `next` needs a state"));
    }
    let members = raw.members.as_ref().map(|m| {
        let at = ["kinds", name, "members"];
        if raw.dir.is_none() {
            ctx.error(&at, format!("kind `{name}`: members need `dir`"));
        }
        let files = m
            .files
            .iter()
            .filter_map(|s| {
                let at = [&at[..], &["files"]].concat();
                if !ctx.rel_path(&at, "member pattern", s) {
                    return None;
                }
                Pattern::compile(s, custom)
                    .map_err(|e| ctx.error(&at, format!("kind `{name}`: {e}")))
                    .ok()
            })
            .collect();
        let ignore_set = glob_set(ctx, &m.ignore, &[&at[..], &["ignore"]].concat());
        let fields = m.fields.as_ref().map(|f| {
            compile_fields(
                ctx,
                custom,
                kinds,
                &[&at[..], &["fields"]].concat(),
                name,
                f,
            )
        });
        MembersDef {
            strict: m.strict,
            files,
            ignore: m.ignore.clone(),
            ignore_set,
            fields,
            extra_fields: m.extra_fields,
        }
    });
    if ctx.errors.len() > errors_before {
        return None;
    }
    Some(KindDef {
        name: name.to_owned(),
        label: raw.label.clone().unwrap_or_else(|| name.to_owned()),
        description: raw.description.clone().unwrap_or_default(),
        file,
        dir,
        entry: raw.entry.clone(),
        new_form,
        unique: raw.new.unique,
        template: raw.template.clone(),
        guide: raw.guide.clone(),
        next: raw.next.as_ref().map(|n| n.summary.clone()),
        nav: raw.nav,
        fields,
        extra_fields: raw.extra_fields,
        state,
        sections: raw.sections.0.clone(),
        members,
    })
}

fn compile_fields(
    ctx: &mut Ctx,
    custom: &BTreeMap<String, Vec<String>>,
    kinds: &[&str],
    table: &[&str],
    kind: &str,
    raw: &Ordered<RawField>,
) -> Vec<FieldDef> {
    raw.0
        .iter()
        .map(|(name, f)| {
            let at = [table, &[name.as_str()]].concat();
            let err = |ctx: &mut Ctx, msg: String| {
                ctx.error(&at, format!("kind `{kind}`, field `{name}`: {msg}"))
            };
            match f.ty {
                FieldType::Enum if f.values.is_empty() => err(ctx, "enum needs `values`".into()),
                FieldType::Ref => match &f.kind {
                    Some(k) if kinds.contains(&k.as_str()) => {}
                    Some(k) => err(ctx, format!("ref to unknown kind `{k}`")),
                    None => err(ctx, "ref needs `kind`".into()),
                },
                _ => {}
            }
            let regex = f.pattern.as_ref().and_then(|p| {
                Regex::new(&format!("^(?:{p})$"))
                    .map_err(|e| err(ctx, format!("bad pattern: {e}")))
                    .ok()
            });
            let default_pattern = f.default.as_ref().and_then(|d| {
                Pattern::compile(d, custom)
                    .map_err(|e| err(ctx, format!("default: {e}")))
                    .ok()
            });
            FieldDef {
                name: name.clone(),
                ty: f.ty,
                required: f.required,
                values: f.values.clone(),
                pattern: f.pattern.clone(),
                kind: f.kind.clone(),
                default: f.default.clone(),
                regex,
                default_pattern,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(src: &str) -> Result<Framework, LoadError> {
        Framework::from_source(
            src,
            BTreeMap::from([("t".to_owned(), "# {{title}}\n".to_owned())]),
        )
    }

    #[test]
    fn kinds_keep_file_order() {
        let fw = load(
            "version = 1\n[kinds.zeta]\nfile = \"z/{slug}.md\"\n[kinds.zeta.fields]\nb = { type = \"text\" }\na = { type = \"text\" }\n[kinds.alpha]\nfile = \"a/{slug}.md\"\n",
        )
        .unwrap();
        let names: Vec<&str> = fw.kinds().iter().map(|k| k.name.as_str()).collect();
        assert_eq!(names, ["zeta", "alpha"]);
        let fields: Vec<&str> = fw.kinds()[0]
            .fields
            .iter()
            .map(|f| f.name.as_str())
            .collect();
        assert_eq!(fields, ["b", "a"]);
    }

    #[test]
    fn reports_every_problem_with_lines() {
        let err = load(
            "version = 1\n\
             [kinds.a]\n\
             file = \"a/{nope}.md\"\n\
             template = \"missing\"\n\
             [kinds.a.fields]\n\
             p = { type = \"ref\", kind = \"ghost\" }\n\
             s = { type = \"enum\" }\n\
             r = { type = \"text\", pattern = \"(\" }\n\
             [kinds.b]\n\
             dir = \"b/{slug}\"\n\
             [kinds.b.sections]\n\
             \"Next\" = \"active\"\n",
        )
        .unwrap_err();
        let got: Vec<(Option<usize>, &str)> = err
            .errors
            .iter()
            .map(|e| (e.line, e.message.as_str()))
            .collect();
        let has = |line: usize, text: &str| {
            assert!(
                got.iter()
                    .any(|(l, m)| *l == Some(line) && m.contains(text)),
                "no `{text}` at line {line} in {got:#?}"
            );
        };
        has(3, "unknown placeholder {nope}");
        has(4, "template `missing`");
        has(6, "unknown kind `ghost`");
        has(7, "enum needs `values`");
        has(8, "bad pattern");
        has(10, "`dir` needs `entry`");
        has(12, "depends on a state");
    }

    #[test]
    fn lines_come_from_spans_not_comments() {
        let err = load(
            "version = 1\n\
             # kinds.a uses a/{nope}.md as an example\n\
             [kinds.a]\n\
             label = \"A\"\n\
             file = \"a/{nope}.md\"\n",
        )
        .unwrap_err();
        assert_eq!(err.errors[0].line, Some(5), "{err}");
    }

    #[test]
    fn rejects_silent_mistakes() {
        let err = load(
            "version = 1\n\
             [check]\n\
             severity = { \"link.noncanonicl\" = \"warn\" }\n\
             [placeholders]\n\
             slug = [\"x-{n}\"]\n\
             handle = [\"{slug}\", \"know-{n}\", \"{slug}\"]\n\
             spare = [\"{n}\"]\n\
             [kinds.a]\n\
             dir = \"a/{handle}\"\n\
             entry = \"..\"\n\
             [kinds.a.fields]\n\
             s = { type = \"enum\", values = [\"x\", \"y\"] }\n\
             [kinds.a.state]\n\
             field = \"s\"\n\
             active = [\"x\"]\n\
             done = [\"x\", \"y\"]\n\
             [kinds.b]\n\
             file = \"\"\n\
             [kinds.c]\n\
             file = \"../c/{slug}.md\"\n\
             [kinds.d]\n\
             file = \"n/{slug}.md\"\n\
             [kinds.e]\n\
             file = \"n/{slug}.md\"\n\
             [tasks]\n\
             markers = { \" \" = \"open\" }\n\
             [tasks.fields]\n\
             priority = { type = \"enum\", values = [\"high\"], syntax = [\"@p({})\"], flags = { \"\" = \"high\" } }\n",
        )
        .unwrap_err();
        let got: Vec<(Option<usize>, &str)> = err
            .errors
            .iter()
            .map(|e| (e.line, e.message.as_str()))
            .collect();
        for (line, text) in [
            (3, "unknown rule `link.noncanonicl`"),
            (5, "{slug} overrides a built-in"),
            (6, "alternative `know-{n}` of {handle} is never used"),
            (6, "alternative `{slug}` of {handle} is never used"),
            (7, "{spare} is used by no pattern"),
            (10, "`entry` must be a file name"),
            (13, "`x` is in two groups"),
            (18, "pattern `` must be a relative path"),
            (20, "pattern `../c/{slug}.md` must be a relative path"),
            (23, "kind `e` is shadowed: kind `d`"),
            (28, "empty flag"),
        ] {
            assert!(
                got.iter()
                    .any(|(l, m)| *l == Some(line) && m.contains(text)),
                "no `{text}` at line {line} in {got:#?}"
            );
        }
    }

    #[test]
    fn partial_overlaps_are_not_shadowing() {
        for def in [
            "[kinds.a]\nfile = \"reference/{slug}.md\"\n[kinds.b]\nfile = \"reference/{path}.md\"\n",
            "[kinds.a]\nfile = \"a/{slug}.md\"\n[kinds.b]\nfile = \"{slug}/{slug}.md\"\n",
            "[kinds.a]\nfile = \"notes/a.md\"\n[kinds.b]\nfile = \"notes/{slug}.md\"\n",
            "[placeholders]\nh = [\"a-{n}\", \"{slug}-{n}\"]\n[kinds.a]\nfile = \"t/{h}.md\"\n",
        ] {
            let src = format!("version = 1\n{def}");
            assert!(load(&src).is_ok(), "{def}: {:?}", load(&src).err());
        }
        let err = load(
            "version = 1\n[kinds.a]\nfile = \"r/{path}.md\"\n[kinds.b]\nfile = \"r/{slug}.md\"\n",
        )
        .unwrap_err();
        assert!(
            err.errors[0].message.contains("kind `b` is shadowed"),
            "{err}"
        );
    }

    #[test]
    fn syntax_errors_carry_the_line() {
        let dir = std::env::temp_dir().join(format!("kbfw-def-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(".kb")).unwrap();
        std::fs::write(
            dir.join(DEFINITION),
            "version = 1\n[kinds.a]\nfile = \"a/{slug}.md\"\nlabl = \"A\"\n",
        )
        .unwrap();
        let err = Framework::load(&dir).unwrap_err();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(err.errors[0].line, Some(4), "{err}");
        assert!(err.errors[0].message.contains("labl"), "{err}");
    }

    #[test]
    fn archive_prefix_must_be_literal() {
        for prefix in ["old[1]/", "old\\\\1/", "a*/"] {
            let err =
                load(&format!("version = 1\n[archive]\nprefix = \"{prefix}\"\n")).unwrap_err();
            assert!(
                err.errors[0].message.contains("glob characters"),
                "{prefix}: {err}"
            );
        }
    }

    #[test]
    fn accessors_expose_archive_templates_tasks_and_policy() {
        let fw = load(
            "version = 1\n[vault]\ntemplates = \"tpl\"\n[archive]\nprefix = \"old/\"\n\
             [policy]\ninclude = [\"notes/*.md\"]\nseverity = { email_address = \"warn\" }\n\
             [tasks]\nmarkers = { \" \" = \"open\", \"x\" = \"done\" }\nopen = [\"open\"]\ndone = [\"done\"]\n\
             [tasks.fields]\npriority = { type = \"enum\", values = [\"hi\", \"lo\"], syntax = [\"@p({})\"] }\n",
        )
        .unwrap();
        assert_eq!(fw.archive_prefix(), Some("old/"));
        assert_eq!(fw.templates_dir(), "tpl");
        assert_eq!(fw.task_open_states(), ["open"]);
        assert_eq!(fw.task_done_states(), ["done"]);
        assert_eq!(fw.task_priorities(), ["hi", "lo"]);
        let hits = fw.policy_scan("notes/a.md", "mail someone@example.org\n");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].severity, crate::PolicySeverity::Warn);
        // `*` stays within one segment, as in `sklad check`.
        assert!(
            fw.policy_scan("notes/sub/a.md", "someone@example.org")
                .is_empty()
        );
        assert!(fw.policy_scan("other.md", "someone@example.org").is_empty());
    }
}
