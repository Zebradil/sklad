//! In-memory cache of the read-only `templates/` directory, with minimal
//! mustache-style `{{var}}` substitution.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

#[derive(Debug, thiserror::Error)]
pub enum TemplateError {
    #[error("template not found: {0}")]
    NotFound(String),
}

/// Snapshot of every `*.md` file under `templates/`. The map key is the
/// template stem (e.g. `daily`, `project`).
#[derive(Debug, Default)]
pub struct Templates {
    inner: RwLock<HashMap<String, String>>,
    root: PathBuf,
}

impl Templates {
    /// Load the templates directory. Missing or unreadable templates produce
    /// an empty cache rather than an error so the server can boot against a
    /// fresh KB.
    pub fn load(kb_root: &Path) -> Self {
        let root = kb_root.join("templates");
        let map = scan(&root);
        Self {
            inner: RwLock::new(map),
            root,
        }
    }

    /// Rescan the templates directory. Currently only called explicitly;
    /// watcher integration is not yet wired up so template edits require a
    /// server restart to take effect.
    pub fn refresh(&self) {
        let fresh = scan(&self.root);
        if let Ok(mut g) = self.inner.write() {
            *g = fresh;
        }
    }

    /// Look up a template by its stem (`daily`, `project`, …). Returns
    /// `None` if the template is not present.
    pub fn get(&self, name: &str) -> Option<String> {
        self.inner.read().ok()?.get(name).cloned()
    }

    /// Fetch + render in one step.
    pub fn render(
        &self,
        name: &str,
        vars: &HashMap<&str, String>,
    ) -> Result<String, TemplateError> {
        let raw = self
            .get(name)
            .ok_or_else(|| TemplateError::NotFound(name.to_owned()))?;
        Ok(render(&raw, vars))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}

fn scan(root: &Path) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let read = match std::fs::read_dir(root) {
        Ok(r) => r,
        Err(_) => return out,
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if let Ok(content) = std::fs::read_to_string(&path) {
            out.insert(stem.to_owned(), content);
        }
    }
    out
}

/// Replace `{{name}}` occurrences with the corresponding value from `vars`.
/// `{{date:FORMAT}}` is resolved through [`format_date`] instead, so the same
/// templates work under Obsidian's Templater and under this server. Any other
/// unknown placeholder is left in place verbatim so an authoring mistake is
/// visible rather than silently substituted with an empty string.
pub fn render(input: &str, vars: &HashMap<&str, String>) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'{' && bytes[i + 1] == b'{' {
            if let Some(end_rel) = input[i + 2..].find("}}") {
                let name = input[i + 2..i + 2 + end_rel].trim();
                match (vars.get(name), name.strip_prefix("date:")) {
                    (Some(v), _) => out.push_str(v),
                    (None, Some(fmt)) => out.push_str(&format_date(fmt, vars)),
                    (None, None) => out.push_str(&input[i..i + 2 + end_rel + 2]),
                }
                i += 2 + end_rel + 2;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Moment.js tokens (the dialect Obsidian's Templater speaks) and their
/// `strftime` equivalents. Order matters: longer tokens must be tried first so
/// `MMMM` is not read as `MM` + `MM`.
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

/// Render a Templater-style `{{date:FORMAT}}` placeholder.
///
/// The instant is the caller's `today`/`date` variable when it parses as a
/// date, so a tool that already resolved "today" in a specific timezone (the
/// journal) stays consistent with itself; otherwise it is now, in UTC. A
/// date-only variable has no time of day, so `HH:mm` renders as midnight.
fn format_date(fmt: &str, vars: &HashMap<&str, String>) -> String {
    let datetime = vars
        .get("today")
        .or_else(|| vars.get("date"))
        .and_then(|s| s.parse::<jiff::civil::Date>().ok())
        .map(|d| d.to_datetime(jiff::civil::Time::midnight()))
        .unwrap_or_else(|| {
            jiff::Timestamp::now()
                .to_zoned(jiff::tz::TimeZone::UTC)
                .datetime()
        });

    let mut spec = String::with_capacity(fmt.len() + 4);
    let mut i = 0;
    'chars: while i < fmt.len() {
        for (token, directive) in DATE_TOKENS {
            if fmt[i..].starts_with(token) {
                spec.push_str(directive);
                i += token.len();
                continue 'chars;
            }
        }
        let ch = fmt[i..].chars().next().unwrap();
        // Literal `%` would otherwise be read as a strftime directive.
        if ch == '%' {
            spec.push_str("%%");
        } else {
            spec.push(ch);
        }
        i += ch.len_utf8();
    }
    datetime.strftime(&spec).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_substitutes_known() {
        let mut vars = HashMap::new();
        vars.insert("title", "Hello".to_owned());
        assert_eq!(render("# {{title}}", &vars), "# Hello");
    }

    #[test]
    fn render_leaves_unknown_verbatim() {
        let vars = HashMap::new();
        assert_eq!(render("# {{title}}", &vars), "# {{title}}");
    }

    fn dated_vars(date: &str) -> HashMap<&'static str, String> {
        let mut vars = HashMap::new();
        vars.insert("today", date.to_owned());
        vars
    }

    #[test]
    fn render_resolves_templater_date_tokens() {
        let vars = dated_vars("2026-08-08");
        assert_eq!(render("{{date:YYYY-MM-DD}}", &vars), "2026-08-08");
        assert_eq!(render("{{date:dddd}}", &vars), "Saturday");
        assert_eq!(render("{{date:DD MMM YY}}", &vars), "08 Aug 26");
        assert_eq!(
            render("{{date:YYYY-MM-DDTHH:mm}}", &vars),
            "2026-08-08T00:00"
        );
    }

    #[test]
    fn render_keeps_literals_around_date_tokens() {
        let vars = dated_vars("2026-08-08");
        assert_eq!(render("day {{date:DD}} 100%", &vars), "day 08 100%");
    }

    #[test]
    fn render_falls_back_to_now_without_a_date_var() {
        let vars = HashMap::new();
        let out = render("{{date:YYYY}}", &vars);
        assert_eq!(out.len(), 4, "expected a 4-digit year, got {out:?}");
        assert!(out.chars().all(|c| c.is_ascii_digit()), "{out}");
    }

    #[test]
    fn render_prefers_an_explicit_var_over_date_parsing() {
        let mut vars = HashMap::new();
        vars.insert("date:YYYY", "override".to_owned());
        assert_eq!(render("{{date:YYYY}}", &vars), "override");
    }

    #[test]
    fn render_trims_inner_spaces() {
        let mut vars = HashMap::new();
        vars.insert("title", "Hi".to_owned());
        assert_eq!(render("{{ title }}", &vars), "Hi");
    }

    #[test]
    fn load_missing_dir_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let t = Templates::load(dir.path());
        assert!(t.get("daily").is_none());
    }

    #[test]
    fn load_reads_md_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("templates")).unwrap();
        std::fs::write(dir.path().join("templates/daily.md"), "# {{today}}").unwrap();
        std::fs::write(dir.path().join("templates/notes.txt"), "ignored").unwrap();
        let t = Templates::load(dir.path());
        assert_eq!(t.get("daily").as_deref(), Some("# {{today}}"));
        assert!(t.get("notes").is_none());
    }
}
