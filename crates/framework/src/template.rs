//! Templates and `sklad new` (plan 12 §4).

use std::collections::BTreeMap;

use jiff::civil::DateTime;
use serde::Serialize;
use serde_json::Value;
use sklad_core::{Document, VaultIndex};
use unicode_normalization::UnicodeNormalization;

use crate::Framework;
use crate::check::{Severity, Violation};
use crate::classify::Role;
use crate::def::{Extra, Form};
use crate::field::{FieldDef, is_empty};
use crate::pattern::Bindings;

#[derive(Debug, Clone)]
pub struct NewOptions {
    /// Supplies `yyyy`, `mm`, `dd`, `{{date}}` and `{{datetime}}`.
    pub now: jiff::ZonedDateTime,
    /// `--bind k=v`; `--slug` binds `slug`; `--in` binds `path`, a prefix
    /// that `{path}` extends with the slug.
    pub bind: Bindings,
    /// `--set k=v`, validated against the schema.
    pub set: Vec<(String, Value)>,
    /// Where a standalone template goes.
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NewFile {
    pub path: String,
    /// Empty when `existing`.
    pub content: String,
    /// A `new.unique` unit that already exists; nothing to write.
    pub existing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NewError {
    #[error("no kind or template named `{0}`")]
    Unknown(String),
    #[error("template `{0}` needs a path")]
    PathRequired(String),
    #[error("placeholder {{{0}}} is not bound")]
    Unbound(String),
    #[error("{0} matches no kind")]
    Unclassified(String),
    #[error("{0} already exists")]
    Exists(String),
    #[error("`{field}`: {message}")]
    Set { field: String, message: String },
    #[error("the new file fails checks:\n{}", .0.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"))]
    Invalid(Vec<Violation>),
}

impl Framework {
    /// The file `sklad new <name> <title>` writes: a unit of kind `name`, or
    /// the standalone template `name` at `opts.path`. `files` are the
    /// vault's files (`Walk::files`), for collisions and `fm.ref`.
    pub fn new_unit(
        &self,
        name: &str,
        title: &str,
        opts: &NewOptions,
        files: &[String],
    ) -> Result<NewFile, NewError> {
        let existing = VaultIndex::new(files.iter().map(String::as_str));
        let today = opts.now.date();
        let mut b = opts.bind.clone();
        let slug = b
            .entry("slug".to_owned())
            .or_insert_with(|| slugify(title))
            .clone();
        // `--in` binds a prefix; `{path}` is that prefix plus the slug.
        let path = match b.get("path") {
            Some(prefix) => format!("{}/{slug}", prefix.trim_matches('/')),
            None => slug,
        };
        b.insert("path".to_owned(), path);
        for (key, format) in [("yyyy", "%Y"), ("mm", "%m"), ("dd", "%d")] {
            b.entry(key.to_owned())
                .or_insert_with(|| today.strftime(format).to_string());
        }

        let (path, template) = if let Some(kind) = self.kind(name) {
            let (pattern, other) = match kind.new_form {
                Form::File => (kind.file.as_ref(), kind.dir.as_ref()),
                Form::Dir => (kind.dir.as_ref(), kind.file.as_ref()),
            };
            let unit = pattern
                .ok_or_else(|| NewError::Unknown(name.to_owned()))?
                .render(&mut b)
                .map_err(NewError::Unbound)?;
            let path = match (kind.new_form, &kind.entry) {
                (Form::Dir, Some(entry)) => format!("{unit}/{entry}"),
                _ => unit.clone(),
            };
            if !self
                .classify(&path)
                .is_some_and(|c| c.kind == kind.name && c.role == Role::Entry && !c.archived)
            {
                return Err(NewError::Unclassified(path));
            }
            let mut taken = vec![unit.clone()];
            taken.extend(other.and_then(|o| o.render(&mut b.clone()).ok()));
            if let Some(a) = &self.archive {
                let mirrored: Vec<String> =
                    taken.iter().map(|t| format!("{}{t}", a.prefix)).collect();
                taken.extend(mirrored);
            }
            if let Some(hit) = taken.iter().find(|t| existing.contains(t)) {
                if kind.unique && *hit == unit {
                    return Ok(NewFile {
                        path,
                        content: String::new(),
                        existing: true,
                    });
                }
                return Err(NewError::Exists(hit.clone()));
            }
            (path, kind.template.clone())
        } else if self.standalone.iter().any(|t| t.name == name) {
            let path = opts
                .path
                .clone()
                .ok_or_else(|| NewError::PathRequired(name.to_owned()))?;
            if self.classify(&path).is_none() {
                return Err(NewError::Unclassified(path));
            }
            if existing.contains(&path) {
                return Err(NewError::Exists(path));
            }
            (path, Some(name.to_owned()))
        } else {
            return Err(NewError::Unknown(name.to_owned()));
        };

        let mut vars = b.clone();
        vars.insert("title".to_owned(), title.to_owned());
        vars.insert("date".to_owned(), today.to_string());
        vars.insert(
            "datetime".to_owned(),
            opts.now.strftime("%Y-%m-%dT%H:%M:%S%:z").to_string(),
        );
        vars.insert("weekday".to_owned(), today.strftime("%A").to_string());
        let content = match template.and_then(|t| self.render_template(&t, &vars)) {
            Some(text) => text,
            None => format!("# {title}\n"),
        };

        let (fields, extra) = self.schema(&path);
        let current = Document::parse(&path, content.as_bytes())
            .map(|d| d.frontmatter)
            .unwrap_or_default();
        let mut updates = Vec::new();
        for f in fields {
            if let Some(p) = &f.default_pattern
                && is_empty(current.get(&f.name))
                && let Ok(value) = p.render(&mut b.clone())
            {
                updates.push((f.name.clone(), Value::String(value)));
            }
        }
        for (key, value) in &opts.set {
            let set_error = |message: String| NewError::Set {
                field: key.clone(),
                message,
            };
            match fields.iter().find(|f| &f.name == key) {
                Some(f) if !is_empty(Some(value)) => f.validate(value).map_err(set_error)?,
                Some(_) => {}
                None if extra == Extra::Allow || fields.is_empty() => {}
                None => return Err(set_error("not in the schema".to_owned())),
            }
            updates.retain(|(k, _)| k != key);
            updates.push((key.clone(), value.clone()));
        }
        let content = set_frontmatter(&content, &updates);

        if let Ok(doc) = Document::parse(&path, content.as_bytes()) {
            let errors: Vec<Violation> = self
                .check_new(&doc, files)
                .into_iter()
                .filter(|v| v.severity == Severity::Error)
                .collect();
            if !errors.is_empty() {
                return Err(NewError::Invalid(errors));
            }
        }
        Ok(NewFile {
            path,
            content,
            existing: false,
        })
    }

    /// The frontmatter schema that applies at `path`.
    fn schema(&self, path: &str) -> (&[FieldDef], Extra) {
        let Some(c) = self.classify(path) else {
            return (&[], Extra::Allow);
        };
        let Some(kind) = self.kind(&c.kind) else {
            return (&[], Extra::Allow);
        };
        match c.role {
            Role::Entry => (&kind.fields, kind.extra_fields),
            Role::Member => kind
                .members
                .as_ref()
                .and_then(|m| m.fields.as_deref().map(|f| (f, m.extra_fields)))
                .unwrap_or((&[], Extra::Allow)),
        }
    }

    /// Renders `<templates>/<name>.md`: `{{var}}` from `vars`, and
    /// `{{date:FORMAT}}` with moment.js tokens. Unknown `{{…}}` stay as
    /// written. `None` when there is no such template.
    pub fn render_template(&self, name: &str, vars: &BTreeMap<String, String>) -> Option<String> {
        self.templates.get(name).map(|t| render(t, vars))
    }
}

fn render(input: &str, vars: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open) = rest.find("{{") {
        let Some(close) = rest[open + 2..].find("}}") else {
            break;
        };
        out.push_str(&rest[..open]);
        let name = rest[open + 2..open + 2 + close].trim();
        match (vars.get(name), name.strip_prefix("date:")) {
            (Some(v), _) => out.push_str(v),
            (None, Some(format)) => out.push_str(&format_date(format, vars)),
            (None, None) => out.push_str(&rest[open..open + 4 + close]),
        }
        rest = &rest[open + 4 + close..];
    }
    out.push_str(rest);
    out
}

/// Moment.js tokens (the dialect of the existing templates) and their
/// strftime equivalents, longest first so `MMMM` is not read as `MM` `MM`.
const DATE_TOKENS: &[(&str, &str)] = &[
    ("YYYY", "%Y"),
    ("YY", "%y"),
    ("MMMM", "%B"),
    ("MMM", "%b"),
    ("MM", "%m"),
    ("dddd", "%A"),
    ("ddd", "%a"),
    ("DD", "%d"),
    ("HH", "%H"),
    ("mm", "%M"),
    ("ss", "%S"),
];

/// The instant is `vars["datetime"]`, else `vars["date"]` at midnight, else
/// now in UTC.
fn format_date(format: &str, vars: &BTreeMap<String, String>) -> String {
    let at = vars
        .get("datetime")
        .and_then(|s| s.get(..19)?.parse::<DateTime>().ok())
        .or_else(|| {
            vars.get("date")
                .and_then(|s| s.parse::<jiff::civil::Date>().ok())
                .map(|d| d.to_datetime(jiff::civil::Time::midnight()))
        })
        .unwrap_or_else(|| {
            jiff::Timestamp::now()
                .to_zoned_datetime(jiff::tz::TimeZone::UTC)
                .datetime()
        });
    let mut spec = String::with_capacity(format.len() + 4);
    let mut rest = format;
    'outer: while let Some(c) = rest.chars().next() {
        for (token, directive) in DATE_TOKENS {
            if let Some(after) = rest.strip_prefix(token) {
                spec.push_str(directive);
                rest = after;
                continue 'outer;
            }
        }
        if c == '%' {
            spec.push_str("%%");
        } else {
            spec.push(c);
        }
        rest = &rest[c.len_utf8()..];
    }
    at.strftime(&spec).to_string()
}

/// NFKD, then ASCII alphanumerics lowercased and every other run turned
/// into one `-`; `untitled` when nothing is left.
pub fn slugify(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last_dash = true;
    for c in input.nfkd() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "untitled".to_owned()
    } else {
        out
    }
}

/// Sets top-level keys in the frontmatter, replacing a key's lines in
/// place or appending it, and adds a block when there is none.
fn set_frontmatter(content: &str, updates: &[(String, Value)]) -> String {
    if updates.is_empty() {
        return content.to_owned();
    }
    let lines: Vec<&str> = content.split_inclusive('\n').collect();
    let close = (lines.first().map(|l| l.trim_end()) == Some("---"))
        .then(|| lines[1..].iter().position(|l| l.trim_end() == "---"))
        .flatten()
        .map(|i| i + 1);
    let (mut block, body): (Vec<String>, &[&str]) = match close {
        Some(end) => (
            lines[1..end].iter().map(|l| (*l).to_owned()).collect(),
            &lines[end + 1..],
        ),
        None => (Vec::new(), &lines[..]),
    };
    for (key, value) in updates {
        let line = format!("{key}: {}\n", yaml(value));
        let own = |l: &String| {
            l.strip_prefix(key.as_str())
                .is_some_and(|r| r.trim_start().starts_with(':'))
        };
        match block.iter().position(own) {
            Some(i) => {
                let continued = block[i + 1..]
                    .iter()
                    .take_while(|l| l.starts_with([' ', '\t', '-']))
                    .count();
                block.splice(i..=i + continued, [line]);
            }
            None => block.push(line),
        }
    }
    format!("---\n{}---\n{}", block.concat(), body.concat())
}

fn yaml(value: &Value) -> String {
    match value {
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(yaml).collect::<Vec<_>>().join(", ")
        ),
        _ => serde_norway::to_string(value)
            .map(|s| s.trim_end().to_owned())
            .unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn renders_vars_and_date_tokens() {
        let v = vars(&[("title", "Hi"), ("date", "2026-08-08")]);
        assert_eq!(render("# {{ title }} {{nope}}", &v), "# Hi {{nope}}");
        assert_eq!(
            render("{{date:YYYY-MM-DD dddd}}", &v),
            "2026-08-08 Saturday"
        );
        assert_eq!(render("{{date:DD MMM YY}} 100%", &v), "08 Aug 26 100%");
        assert_eq!(render("{{date:YYYY-MM-DDTHH:mm}}", &v), "2026-08-08T00:00");
        let v = vars(&[("datetime", "2026-08-08T09:05:00+02:00")]);
        assert_eq!(render("{{date:HH:mm}}", &v), "09:05");
        assert_eq!(render("unclosed {{x", &v), "unclosed {{x");
    }

    #[test]
    fn slugs() {
        assert_eq!(slugify("Learning German"), "learning-german");
        assert_eq!(slugify("Café Olé!"), "cafe-ole");
        assert_eq!(slugify("foo   ---   bar"), "foo-bar");
        assert_eq!(slugify("Привет"), "untitled");
        assert_eq!(slugify("My Project #1"), "my-project-1");
    }

    #[test]
    fn frontmatter_updates() {
        let src = "---\nstate: intake\ntags:\n  - a\nissue:\n---\n# T\n";
        let out = set_frontmatter(
            src,
            &[
                ("tags".to_owned(), json!(["x", "y"])),
                ("issue".to_owned(), json!("org/repo#12")),
                ("project".to_owned(), json!("p")),
            ],
        );
        assert_eq!(
            out,
            "---\nstate: intake\ntags: [x, y]\nissue: org/repo#12\nproject: p\n---\n# T\n"
        );
        assert_eq!(
            set_frontmatter("# T\n", &[("a".to_owned(), json!(1))]),
            "---\na: 1\n---\n# T\n"
        );
    }
}
