//! Checkbox tasks and their metadata tokens (plan 12 §2, mechanism M7).

use jiff::civil::Date;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sklad_core::Document;

use crate::Framework;
use crate::check::Severity;
use crate::def::{Ctx, Ordered};
use crate::field::{FieldType, is_date};

/// The task fields `next` gives meaning to. Their spelling is data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Key {
    Due,
    Scheduled,
    Start,
    Done,
    Cancelled,
    Recurrence,
    Id,
    Priority,
}

const KEYS: [(&str, Key, FieldType); 8] = [
    ("due", Key::Due, FieldType::Date),
    ("scheduled", Key::Scheduled, FieldType::Date),
    ("start", Key::Start, FieldType::Date),
    ("done", Key::Done, FieldType::Date),
    ("cancelled", Key::Cancelled, FieldType::Date),
    ("recurrence", Key::Recurrence, FieldType::Text),
    ("id", Key::Id, FieldType::Text),
    ("priority", Key::Priority, FieldType::Enum),
];

/// One checkbox item with its metadata.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Task {
    pub path: String,
    /// 1-based.
    pub line: usize,
    /// Heading trail of the enclosing section.
    pub section: Vec<String>,
    /// The item text without metadata tokens; `#tags` stay.
    pub text: String,
    /// The source line as written.
    pub raw: String,
    #[serde(skip)]
    pub marker: char,
    pub state: String,
    pub due: Option<Date>,
    pub scheduled: Option<Date>,
    pub start: Option<Date>,
    pub done: Option<Date>,
    pub cancelled: Option<Date>,
    /// An `enum` value of the priority field; the first value ranks highest.
    pub priority: Option<String>,
    pub recurrence: Option<String>,
    pub id: Option<String>,
    /// Without the leading `#`.
    pub tags: Vec<String>,
    #[serde(skip)]
    pub(crate) issues: Vec<Issue>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Issue {
    /// `task.alias`: a token written in a non-canonical spelling.
    Alias(String),
    /// `task.token`: a bad value or an unknown token.
    Token(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawTasks {
    #[serde(default)]
    markers: Ordered<String>,
    #[serde(default)]
    open: Vec<String>,
    /// States that close a task with its `done` date (`task.done_date`).
    #[serde(default)]
    done: Vec<String>,
    /// Priority values that count as high in `next` (ADR 0001 §6).
    #[serde(default)]
    high: Vec<String>,
    owner_priority: Option<OwnerPriority>,
    #[serde(default = "warn")]
    aliases: Severity,
    tag: Option<String>,
    #[serde(default)]
    fields: Ordered<RawTaskField>,
}

/// `[tasks] owner_priority`: a frontmatter field of the unit that owns a
/// task, ranked on the task priority scale. `next` sorts by it within a
/// bucket, so a project's priority outranks its tasks' own.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OwnerPriority {
    pub field: String,
    /// Stands for an owner without the field, or with a value off the scale.
    pub default: String,
}

fn warn() -> Severity {
    Severity::Warn
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTaskField {
    #[serde(rename = "type")]
    ty: FieldType,
    #[serde(default)]
    values: Vec<String>,
    syntax: Vec<String>,
    /// Bare tokens that stand for a value, such as `⏫` for `high`.
    #[serde(default)]
    flags: Ordered<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct Syntax {
    /// As written, with `{}` for the value.
    pub source: String,
    prefix: Regex,
    pub before: String,
    pub after: String,
}

#[derive(Debug, Clone)]
pub(crate) struct TaskField {
    pub name: String,
    pub key: Key,
    pub ty: FieldType,
    pub values: Vec<String>,
    /// The first is canonical.
    pub syntax: Vec<Syntax>,
    flags: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub(crate) struct TasksDef {
    pub markers: Vec<(char, String)>,
    /// Open states; the first is "not started", later ones count as started.
    pub open: Vec<String>,
    pub done: Vec<String>,
    pub high: Vec<String>,
    pub owner_priority: Option<OwnerPriority>,
    pub aliases: Severity,
    pub tag: Option<String>,
    tag_re: Option<Regex>,
    /// In definition order.
    pub fields: Vec<TaskField>,
    /// Token shapes taken from the canonical syntaxes, such as `@word(`.
    unknown: Vec<Regex>,
}

impl TasksDef {
    pub(crate) fn priorities(&self) -> &[String] {
        self.fields
            .iter()
            .find(|f| f.key == Key::Priority)
            .map_or(&[], |f| f.values.as_slice())
    }

    pub(crate) fn compile(ctx: &mut Ctx, raw: RawTasks) -> Self {
        let mut markers = Vec::new();
        for (m, state) in raw.markers.0 {
            let mut chars = m.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => markers.push((c, state)),
                _ => ctx.error(
                    &["tasks", "markers"],
                    format!("task marker `{m}` must be one character"),
                ),
            }
        }
        for (key, list) in [("open", &raw.open), ("done", &raw.done)] {
            for s in list {
                if !markers.iter().any(|(_, state)| state == s) {
                    ctx.error(&["tasks", key], format!("{key} state `{s}` has no marker"));
                }
            }
        }
        for s in raw.done.iter().filter(|s| raw.open.contains(s)) {
            ctx.error(
                &["tasks", "done"],
                format!("state `{s}` is both open and done"),
            );
        }
        let tag_re = raw.tag.as_ref().and_then(|t| {
            Regex::new(&format!(r"(?:^|[\s(\[,;!?])({t})"))
                .map_err(|e| ctx.error(&["tasks", "tag"], format!("bad tag pattern: {e}")))
                .ok()
        });
        let mut fields = Vec::new();
        let mut unknown: Vec<Regex> = Vec::new();
        for (name, f) in raw.fields.0 {
            let at = ["tasks", "fields", name.as_str()];
            let Some((_, key, ty)) = KEYS.iter().find(|(n, ..)| *n == name) else {
                let known: Vec<&str> = KEYS.iter().map(|(n, ..)| *n).collect();
                ctx.error(
                    &at,
                    format!("unknown task field `{name}`; known: {}", known.join(", ")),
                );
                continue;
            };
            if f.ty != *ty {
                ctx.error(
                    &at,
                    format!("task field `{name}` must have type \"{}\"", ty.as_str()),
                );
            }
            if *ty == FieldType::Enum && f.values.is_empty() {
                ctx.error(&at, format!("task field `{name}`: enum needs `values`"));
            }
            if f.syntax.is_empty() {
                ctx.error(&at, format!("task field `{name}` needs a `syntax`"));
            }
            let mut syntax = Vec::new();
            for (i, s) in f.syntax.iter().enumerate() {
                let Some((before, after)) = s
                    .split_once("{}")
                    .filter(|(b, a)| !b.trim().is_empty() && !a.contains("{}"))
                else {
                    ctx.error(
                        &at,
                        format!("task syntax `{s}` needs text before one `{{}}`"),
                    );
                    continue;
                };
                // Spaces in a spelling such as `📅 {}` match any run of spaces.
                let prefix = before
                    .split(' ')
                    .map(regex::escape)
                    .collect::<Vec<_>>()
                    .join(r"\s*");
                let Ok(prefix) = Regex::new(&prefix) else {
                    continue;
                };
                if i == 0 {
                    shape(before, &mut unknown);
                }
                syntax.push(Syntax {
                    source: s.clone(),
                    prefix,
                    before: before.to_owned(),
                    after: after.to_owned(),
                });
            }
            for (flag, value) in &f.flags.0 {
                if flag.trim().is_empty() {
                    ctx.error(&at, format!("task field `{name}` has an empty flag"));
                }
                if !f.values.contains(value) {
                    ctx.error(&at, format!("flag `{flag}`: `{value}` is not a value"));
                }
            }
            fields.push(TaskField {
                name,
                key: *key,
                ty: f.ty,
                values: f.values,
                syntax,
                flags: f.flags.0,
            });
        }
        let priorities = fields
            .iter()
            .find(|f| f.key == Key::Priority)
            .map(|f| f.values.as_slice())
            .unwrap_or_default();
        for v in raw.high.iter().filter(|v| !priorities.contains(v)) {
            ctx.error(&["tasks", "high"], format!("`{v}` is not a priority value"));
        }
        if let Some(o) = raw.owner_priority.as_ref()
            && !priorities.contains(&o.default)
        {
            ctx.error(
                &["tasks", "owner_priority"],
                format!("`{}` is not a priority value", o.default),
            );
        }
        Self {
            markers,
            open: raw.open,
            done: raw.done,
            high: raw.high,
            owner_priority: raw.owner_priority,
            aliases: raw.aliases,
            tag: raw.tag,
            tag_re,
            fields,
            unknown,
        }
    }

    fn state(&self, marker: char) -> Option<&str> {
        self.markers
            .iter()
            .find(|(m, _)| *m == marker)
            .map(|(_, s)| s.as_str())
    }

    pub(crate) fn is_open(&self, state: &str) -> bool {
        self.open.iter().any(|s| s == state)
    }

    /// The rank of a priority value; 0 is the highest.
    pub(crate) fn priority_rank(&self, value: &str) -> Option<usize> {
        self.field(Key::Priority)?
            .values
            .iter()
            .position(|v| v == value)
    }

    pub(crate) fn field(&self, key: Key) -> Option<&TaskField> {
        self.fields.iter().find(|f| f.key == key)
    }

    /// Splits item text into fields, tags, and the remaining words. Only
    /// the last valid token of a field leaves the text.
    fn parse_text(&self, text: &str, task: &mut Task) {
        struct Hit<'a> {
            start: usize,
            value_start: usize,
            value_end: usize,
            /// Known when the spelling closes the value, as `)` does.
            end: Option<usize>,
            field: &'a TaskField,
            alias: Option<&'a str>,
            fixed: Option<&'a str>,
        }
        let code = code_spans(text);
        // A token starts a word and lies outside code spans.
        let starts_token = |at: usize| {
            !code.iter().any(|r| r.contains(&at))
                && text[..at]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
        };
        let mut hits = Vec::new();
        for field in &self.fields {
            for (i, syn) in field.syntax.iter().enumerate() {
                for m in syn.prefix.find_iter(text) {
                    if !starts_token(m.start()) {
                        continue;
                    }
                    let value_end = if syn.after.is_empty() {
                        None
                    } else {
                        match text[m.end()..].find(&syn.after) {
                            Some(rel) => Some(m.end() + rel),
                            None => continue,
                        }
                    };
                    hits.push(Hit {
                        start: m.start(),
                        value_start: m.end(),
                        value_end: value_end.unwrap_or(m.end()),
                        end: value_end.map(|v| v + syn.after.len()),
                        field,
                        alias: (i > 0).then_some(syn.source.as_str()),
                        fixed: None,
                    });
                }
            }
            for (flag, value) in &field.flags {
                for (at, _) in text.match_indices(flag.as_str()) {
                    if !starts_token(at) {
                        continue;
                    }
                    hits.push(Hit {
                        start: at,
                        value_start: at + flag.len(),
                        value_end: at + flag.len(),
                        end: Some(at + flag.len()),
                        field,
                        alias: Some(flag),
                        fixed: Some(value),
                    });
                }
            }
        }
        hits.sort_by_key(|h| h.start);
        let tags: Vec<(usize, usize)> = self
            .tag_re
            .iter()
            .flat_map(|re| re.captures_iter(text))
            .filter_map(|c| c.get(1).map(|m| (m.start(), m.end())))
            .filter(|(s, _)| !code.iter().any(|r| r.contains(s)))
            .collect();

        // Every recognised token, and the ones removed from the text.
        let mut seen: Vec<(usize, usize)> = Vec::new();
        // The last valid token of each field counts and leaves the text;
        // `serialize_task` appends the canonical token last, so a re-parse
        // keeps the meaning.
        let mut winners: Vec<(Key, (usize, usize))> = Vec::new();
        let mut keys: Vec<Key> = Vec::new();
        for (i, hit) in hits.iter().enumerate() {
            if seen.last().is_some_and(|(_, end)| hit.start < *end) {
                continue;
            }
            let (end, value) = match (hit.end, hit.fixed) {
                (Some(end), Some(fixed)) => (end, fixed),
                (Some(end), None) => (end, text[hit.value_start..hit.value_end].trim()),
                (None, _) => {
                    // An open spelling ends at the next token or tag.
                    let limit = hits[i + 1..]
                        .iter()
                        .map(|h| h.start)
                        .chain(tags.iter().map(|(s, _)| *s))
                        .filter(|s| *s >= hit.value_start)
                        .min()
                        .unwrap_or(text.len());
                    let region = &text[hit.value_start..limit];
                    let lead = region.len() - region.trim_start().len();
                    let value = match hit.field.ty {
                        FieldType::Text => region.trim(),
                        _ => region.split_whitespace().next().unwrap_or(""),
                    };
                    (hit.value_start + lead + value.len(), value)
                }
            };
            seen.push((hit.start, end));
            let name = &hit.field.name;
            if keys.contains(&hit.field.key) {
                task.issues.push(Issue::Token(format!(
                    "repeated `{name}` token; the last valid one counts"
                )));
            }
            keys.push(hit.field.key);
            if let Some(alias) = hit.alias {
                task.issues.push(Issue::Alias(format!(
                    "`{alias}` is not canonical for `{name}`; write `{}`",
                    hit.field.syntax[0].source
                )));
            }
            if self.set(task, hit.field, value) {
                winners.retain(|(k, _)| *k != hit.field.key);
                winners.push((hit.field.key, (hit.start, end)));
            } else {
                task.issues
                    .push(Issue::Token(format!("bad `{name}` value")));
            }
        }
        let mut removed: Vec<(usize, usize)> = winners.into_iter().map(|(_, r)| r).collect();
        removed.sort_unstable();

        let inside =
            |ranges: &[(usize, usize)], at: usize| ranges.iter().any(|(a, b)| at >= *a && at < *b);
        task.tags = tags
            .iter()
            .filter(|(s, _)| !inside(&seen, *s))
            .map(|(s, e)| {
                text[*s..*e]
                    .trim_start_matches(|c: char| !c.is_alphanumeric())
                    .to_owned()
            })
            .collect();
        for re in &self.unknown {
            for c in re.captures_iter(text) {
                let Some(m) = c.get(1) else { continue };
                if !inside(&seen, m.start()) && !code.iter().any(|r| r.contains(&m.start())) {
                    task.issues
                        .push(Issue::Token(format!("unknown token `{}`", m.as_str())));
                }
            }
        }
        let mut rest = String::new();
        let mut at = 0;
        for (start, end) in &removed {
            rest.push_str(&text[at..*start]);
            rest.push(' ');
            at = *end;
        }
        rest.push_str(&text[at..]);
        task.text = rest.split_whitespace().collect::<Vec<_>>().join(" ");
    }

    /// Stores a valid value; `false` when the value is bad.
    fn set(&self, task: &mut Task, field: &TaskField, value: &str) -> bool {
        let date = is_date(value).then(|| value.parse::<Date>().ok()).flatten();
        match field.key {
            Key::Due | Key::Scheduled | Key::Start | Key::Done | Key::Cancelled => {
                let slot = match field.key {
                    Key::Due => &mut task.due,
                    Key::Scheduled => &mut task.scheduled,
                    Key::Start => &mut task.start,
                    Key::Done => &mut task.done,
                    _ => &mut task.cancelled,
                };
                if date.is_some() {
                    *slot = date;
                }
                date.is_some()
            }
            Key::Priority if !field.values.iter().any(|v| v == value) => false,
            Key::Recurrence | Key::Id if value.is_empty() => false,
            Key::Priority | Key::Recurrence | Key::Id => {
                let slot = match field.key {
                    Key::Priority => &mut task.priority,
                    Key::Recurrence => &mut task.recurrence,
                    _ => &mut task.id,
                };
                *slot = Some(value.to_owned());
                true
            }
        }
    }
}

/// Byte ranges of inline code spans: a run of backticks up to the next run
/// of the same length.
fn code_spans(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut spans = Vec::new();
    let mut at = 0;
    while let Some(open) = text[at..].find('`').map(|i| at + i) {
        let ticks = text[open..].len() - text[open..].trim_start_matches('`').len();
        let mut search = open + ticks;
        let close = loop {
            let Some(next) = text[search..].find('`').map(|i| search + i) else {
                break None;
            };
            let run = text[next..].len() - text[next..].trim_start_matches('`').len();
            if run == ticks {
                break Some(next + run);
            }
            search = next + run;
        };
        match close {
            Some(end) => {
                spans.push(open..end);
                at = end;
            }
            None => at = open + ticks,
        }
    }
    spans
}

/// `@due(` gives the shape `@<word>(`, so `@typo(` is reported as unknown.
fn shape(before: &str, out: &mut Vec<Regex>) {
    let sigil: String = before
        .chars()
        .take_while(|c| !c.is_alphanumeric() && !c.is_whitespace())
        .collect();
    let rest = &before[sigil.len()..];
    let word_len = rest
        .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-'))
        .unwrap_or(rest.len());
    let opener = &rest[word_len..];
    if sigil.is_empty()
        || word_len == 0
        || opener.is_empty()
        || opener.contains(char::is_whitespace)
    {
        return;
    }
    let re = format!(
        r"(?:^|\s)({}[A-Za-z][\w-]*{})",
        regex::escape(&sigil),
        regex::escape(opener)
    );
    if !out.iter().any(|r| r.as_str() == re)
        && let Ok(re) = Regex::new(&re)
    {
        out.push(re);
    }
}

impl Framework {
    /// The checkbox items of `doc` whose marker the definition maps to a
    /// state, with their metadata parsed.
    pub fn parse_tasks(&self, doc: &Document) -> Vec<Task> {
        let Some(def) = &self.tasks else {
            return Vec::new();
        };
        let lines: Vec<&str> = doc.raw.lines().collect();
        doc.checkboxes
            .iter()
            .filter_map(|cb| {
                let state = def.state(cb.marker)?;
                let mut task = Task {
                    path: doc.path.clone(),
                    line: cb.line,
                    section: doc
                        .sections
                        .get(cb.section)
                        .map(|s| s.trail.clone())
                        .unwrap_or_default(),
                    text: String::new(),
                    raw: lines
                        .get(cb.line - 1)
                        .copied()
                        .unwrap_or_default()
                        .to_owned(),
                    marker: cb.marker,
                    state: state.to_owned(),
                    due: None,
                    scheduled: None,
                    start: None,
                    done: None,
                    cancelled: None,
                    priority: None,
                    recurrence: None,
                    id: None,
                    tags: Vec::new(),
                    issues: Vec::new(),
                };
                def.parse_text(&cb.text, &mut task);
                Some(task)
            })
            .collect()
    }

    /// The task as one line in canonical form: the list prefix from `raw`
    /// (or `- `), the marker for its state, its text, then each field in
    /// definition order in its canonical spelling.
    pub fn serialize_task(&self, task: &Task) -> String {
        let prefix = task.raw.find('[').map_or("- ", |i| &task.raw[..i]);
        let Some(def) = &self.tasks else {
            return format!("{prefix}[{}] {}", task.marker, task.text);
        };
        let marker = def
            .markers
            .iter()
            .find(|(_, s)| *s == task.state)
            .map_or(task.marker, |(m, _)| *m);
        let mut parts = vec![task.text.clone()];
        for field in &def.fields {
            let date = |d: Option<Date>| d.map(|d| d.to_string());
            let value = match field.key {
                Key::Due => date(task.due),
                Key::Scheduled => date(task.scheduled),
                Key::Start => date(task.start),
                Key::Done => date(task.done),
                Key::Cancelled => date(task.cancelled),
                Key::Recurrence => task.recurrence.clone(),
                Key::Id => task.id.clone(),
                Key::Priority => task.priority.clone(),
            };
            if let (Some(value), Some(syn)) = (value, field.syntax.first()) {
                parts.push(format!("{}{value}{}", syn.before, syn.after));
            }
        }
        parts.retain(|p| !p.is_empty());
        format!("{prefix}[{marker}] {}", parts.join(" "))
            .trim_end()
            .to_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    const DEF: &str = r##"
version = 1
[tasks]
markers  = { " " = "open", "/" = "in-progress", "x" = "done", "X" = "done", "-" = "cancelled" }
open     = ["open", "in-progress"]
tag      = '#[A-Za-z][\w/-]*'
[tasks.fields]
due        = { type = "date", syntax = ["@due({})", "📅 {}"] }
scheduled  = { type = "date", syntax = ["@scheduled({})"] }
done       = { type = "date", syntax = ["@done({})"] }
recurrence = { type = "text", syntax = ["@every({})", "🔁 {}"] }
id         = { type = "text", syntax = ["@id({})"] }
priority   = { type = "enum", values = ["highest", "high", "medium", "low", "lowest"], syntax = ["@priority({})"], flags = { "⏫" = "high" } }
"##;

    fn fw() -> Framework {
        Framework::from_source(DEF, BTreeMap::new()).unwrap()
    }

    fn tasks(src: &str) -> Vec<Task> {
        fw().parse_tasks(&Document::parse("notes/x.md", src.as_bytes()).unwrap())
    }

    #[test]
    fn canonical_tokens() {
        let t = &tasks(
            "# Plan\n\n- [ ] File the issue @due(2026-11-20) @priority(high) #work @id(a1)\n",
        )[0];
        assert_eq!(t.text, "File the issue #work");
        assert_eq!(t.due, Some(jiff::civil::date(2026, 11, 20)));
        assert_eq!(t.priority.as_deref(), Some("high"));
        assert_eq!(t.id.as_deref(), Some("a1"));
        assert_eq!(t.tags, ["work"]);
        assert_eq!(t.state, "open");
        assert_eq!(t.section, ["Plan"]);
        assert_eq!(t.line, 3);
        assert!(t.issues.is_empty(), "{:?}", t.issues);
    }

    #[test]
    fn aliases_and_flags_parse_and_are_flagged() {
        let t = &tasks("- [/] Review ⏫ 📅 2026-05-02 🔁 every week #x\n")[0];
        assert_eq!(t.state, "in-progress");
        assert_eq!(t.priority.as_deref(), Some("high"));
        assert_eq!(t.due, Some(jiff::civil::date(2026, 5, 2)));
        assert_eq!(t.recurrence.as_deref(), Some("every week"));
        assert_eq!(t.tags, ["x"]);
        assert_eq!(t.text, "Review #x");
        let aliases = t
            .issues
            .iter()
            .filter(|i| matches!(i, Issue::Alias(_)))
            .count();
        assert_eq!(aliases, 3, "{:?}", t.issues);
        assert!(
            t.issues.contains(&Issue::Alias(
                "`📅 {}` is not canonical for `due`; write `@due({})`".to_owned()
            )),
            "{:?}",
            t.issues
        );
    }

    fn messages(t: &Task) -> Vec<&str> {
        t.issues
            .iter()
            .map(|i| match i {
                Issue::Token(m) | Issue::Alias(m) => m.as_str(),
            })
            .collect()
    }

    #[test]
    fn bad_values_and_unknown_tokens() {
        let t =
            &tasks("- [ ] X @due(2026-13-01) @dew(2026-01-01) @priority(urgent) mail@host(x)\n")[0];
        assert_eq!(t.due, None);
        assert_eq!(t.priority, None);
        assert_eq!(
            messages(t),
            [
                "bad `due` value",
                "bad `priority` value",
                "unknown token `@dew(`"
            ]
        );
        assert_eq!(
            t.text,
            "X @due(2026-13-01) @dew(2026-01-01) @priority(urgent) mail@host(x)"
        );
    }

    #[test]
    fn repeated_tokens_keep_their_meaning_through_serialize() {
        let fw = fw();
        let round = |line: &str| {
            let doc = Document::parse("n.md", line.as_bytes()).unwrap();
            let t = fw.parse_tasks(&doc).remove(0);
            let again = fw.serialize_task(&t);
            let doc = Document::parse("n.md", again.as_bytes()).unwrap();
            let u = fw.parse_tasks(&doc).remove(0);
            assert_eq!(
                (t.due, &t.priority),
                (u.due, &u.priority),
                "{line} -> {again}"
            );
            (t, again)
        };
        let (t, again) = round("- [ ] A @due(2026-01-01) @due(2026-02-02)\n");
        assert_eq!(t.due, Some(jiff::civil::date(2026, 2, 2)));
        assert_eq!(
            messages(&t),
            ["repeated `due` token; the last valid one counts"]
        );
        assert_eq!(again, "- [ ] A @due(2026-01-01) @due(2026-02-02)");
        let (t, again) = round("- [ ] Q @due(2026-01-01) @due(2026-13-01)\n");
        assert_eq!(t.due, Some(jiff::civil::date(2026, 1, 1)));
        assert_eq!(again, "- [ ] Q @due(2026-13-01) @due(2026-01-01)");
        let (t, _) = round("- [ ] P @priority(high) @priority(low) @priority(urgent)\n");
        assert_eq!(t.priority.as_deref(), Some("low"));
        assert_eq!(t.text, "P @priority(high) @priority(urgent)");
    }

    #[test]
    fn tokens_need_a_word_start_and_skip_code() {
        let t = &tasks(
            "- [ ] Run `x @due(2026-01-01) #tag` then foo@due(2026-01-02) @due(2026-01-03)
",
        )[0];
        assert_eq!(t.due, Some(jiff::civil::date(2026, 1, 3)));
        assert!(t.tags.is_empty());
        assert!(t.issues.is_empty(), "{:?}", t.issues);
        assert_eq!(
            t.text,
            "Run `x @due(2026-01-01) #tag` then foo@due(2026-01-02)"
        );
        assert_eq!(
            code_spans("a ``b ` c`` d `e"),
            vec![std::ops::Range { start: 2, end: 11 }]
        );
    }

    #[test]
    fn url_fragments_are_not_tags_and_unknown_markers_are_skipped() {
        let ts = tasks("- [ ] See https://example.com/p#frag and #real\n- [>] forwarded\n");
        assert_eq!(ts.len(), 1);
        assert_eq!(ts[0].tags, ["real"]);
    }

    #[test]
    fn serialize_writes_canonical_tokens() {
        let fw = fw();
        let doc = Document::parse(
            "n.md",
            "  * [X] Review ⏫ 📅 2026-05-02 #x @done(2026-05-03)\n- [ ]\n".as_bytes(),
        )
        .unwrap();
        let ts = fw.parse_tasks(&doc);
        assert_eq!(
            fw.serialize_task(&ts[0]),
            "  * [x] Review #x @due(2026-05-02) @done(2026-05-03) @priority(high)"
        );
        assert_eq!(fw.serialize_task(&ts[1]), "- [ ]");
        let mut t = ts[1].clone();
        t.text = "New".to_owned();
        t.raw.clear();
        t.state = "cancelled".to_owned();
        assert_eq!(fw.serialize_task(&t), "- [-] New");
    }

    #[test]
    fn definition_errors() {
        let bad = "version = 1\n[tasks]\nmarkers = { \"xx\" = \"done\" }\nopen = [\"open\"]\n[tasks.fields]\nwhen = { type = \"date\", syntax = [\"@when({})\"] }\ndue = { type = \"text\", syntax = [\"@due\"] }\n";
        let err = Framework::from_source(bad, BTreeMap::new()).unwrap_err();
        let msgs: Vec<&str> = err.errors.iter().map(|e| e.message.as_str()).collect();
        assert!(msgs.iter().any(|m| m.contains("one character")), "{msgs:?}");
        assert!(
            msgs.iter().any(|m| m.contains("`open` has no marker")),
            "{msgs:?}"
        );
        assert!(
            msgs.iter().any(|m| m.contains("unknown task field `when`")),
            "{msgs:?}"
        );
        assert!(
            msgs.iter().any(|m| m.contains("must have type \"date\"")),
            "{msgs:?}"
        );
        assert!(
            msgs.iter()
                .any(|m| m.contains("needs text before one `{}`")),
            "{msgs:?}"
        );
    }
}
