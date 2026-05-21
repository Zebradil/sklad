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
/// Unknown placeholders are left in place verbatim so an authoring mistake is
/// visible rather than silently substituted with an empty string.
pub fn render(input: &str, vars: &HashMap<&str, String>) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'{' && bytes[i + 1] == b'{' {
            if let Some(end_rel) = input[i + 2..].find("}}") {
                let name = input[i + 2..i + 2 + end_rel].trim();
                match vars.get(name) {
                    Some(v) => out.push_str(v),
                    None => out.push_str(&input[i..i + 2 + end_rel + 2]),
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
