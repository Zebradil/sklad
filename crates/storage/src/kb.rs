//! The KB as the server reads it: the framework definition and an in-memory
//! index over every document, built whole and swapped behind an `Arc`
//! (plan 13 §2). Readers keep the snapshot they took; a rebuild never blocks
//! them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Instant, SystemTime};

use sklad_core::{Document, Vault, VaultIndex};
use sklad_framework::{Framework, LoadError};
use sklad_retrieval::Index;

#[derive(Debug, thiserror::Error)]
pub enum KbError {
    #[error("{0}")]
    Definition(#[from] LoadError),
}

/// Parts of the definition the tools read often, taken from the loaded
/// framework.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    /// `[archive] prefix` without its trailing `/`.
    pub archive: Option<String>,
    /// `[vault] templates`.
    pub templates: String,
    /// `[tasks] open`: the task states that count as open; the first is
    /// "not started".
    pub open_states: Vec<String>,
    /// `[tasks] done`: the states that close a task with its done date.
    pub done_states: Vec<String>,
    /// The task priority values, highest first.
    pub priorities: Vec<String>,
}

impl Settings {
    fn of(fw: &Framework) -> Self {
        Self {
            archive: fw
                .archive_prefix()
                .map(|p| p.trim_end_matches('/').to_owned())
                .filter(|p| !p.is_empty()),
            templates: fw.templates_dir().trim_end_matches('/').to_owned(),
            open_states: fw.task_open_states().to_vec(),
            done_states: fw.task_done_states().to_vec(),
            priorities: fw.task_priorities().to_vec(),
        }
    }

    pub fn is_open(&self, state: &str) -> bool {
        self.open_states.iter().any(|s| s == state)
    }

    /// Rank of a priority value, highest first; unknown values last.
    pub fn priority_rank(&self, value: Option<&str>) -> usize {
        value
            .and_then(|v| self.priorities.iter().position(|p| p == v))
            .unwrap_or(usize::MAX)
    }

    /// `path` under the archive prefix, or `None` without an archive.
    pub fn archived(&self, path: &str) -> Option<String> {
        self.archive.as_ref().map(|a| format!("{a}/{path}"))
    }
}

/// One consistent view of the KB.
pub struct Snapshot {
    pub framework: Framework,
    pub settings: Settings,
    pub index: Index,
    /// Every walked file, markdown or not, sorted.
    pub files: Vec<String>,
    pub vault: VaultIndex,
    /// File modification times, epoch seconds.
    mtimes: HashMap<String, i64>,
}

impl Snapshot {
    fn build(root: &Path, framework: Framework) -> Self {
        let exclude = framework.exclude();
        let exclude: Vec<&str> = exclude.iter().map(String::as_str).collect();
        let walk = Vault::walk(root, &exclude);
        for e in &walk.errors {
            tracing::warn!(error = %e, "kb walk: skipped a file");
        }
        let mtimes = walk
            .documents
            .iter()
            .filter_map(|d| Some((d.path.clone(), mtime(&root.join(&d.path))?)))
            .collect();
        let vault = walk.index();
        let index = Index::build(walk.documents, &vault);
        Self {
            settings: Settings::of(&framework),
            framework,
            index,
            files: walk.files,
            vault,
            mtimes,
        }
    }

    /// Every parsed markdown document, sorted by path.
    pub fn docs(&self) -> &[Document] {
        self.index.documents()
    }

    pub fn doc(&self, path: &str) -> Option<&Document> {
        self.index.document(path)
    }

    /// Whether the walk listed `path` (vault-relative, any file type).
    pub fn has_file(&self, path: &str) -> bool {
        self.files
            .binary_search_by(|f| f.as_str().cmp(path))
            .is_ok()
    }

    /// Whether the walk would skip `path`, existing or not: hidden, or
    /// excluded by the definition. Writes must refuse these, or a private
    /// directory could be filled (and read back through the write result)
    /// over MCP.
    pub fn is_excluded(&self, path: &str) -> bool {
        self.framework.is_skipped(path)
    }

    /// Modification time of `path`, epoch seconds; 0 when unknown.
    pub fn mtime(&self, path: &str) -> i64 {
        self.mtimes.get(path).copied().unwrap_or(0)
    }
}

fn mtime(path: &Path) -> Option<i64> {
    let t = path.metadata().and_then(|m| m.modified()).ok()?;
    let secs = t.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs();
    i64::try_from(secs).ok()
}

/// The current snapshot and the means to replace it.
pub struct Kb {
    root: PathBuf,
    current: RwLock<Arc<Snapshot>>,
    /// Serializes rebuilds, so an older walk never replaces a newer one.
    rebuilding: Mutex<()>,
}

impl Kb {
    /// Loads the definition and builds the first snapshot. Fails, naming
    /// the definition file, when it is missing or invalid.
    pub fn load(root: &Path) -> Result<Self, KbError> {
        let framework = Framework::load(root)?;
        let snapshot = Snapshot::build(root, framework);
        log_built(&snapshot, None);
        Ok(Self {
            root: root.to_path_buf(),
            current: RwLock::new(Arc::new(snapshot)),
            rebuilding: Mutex::new(()),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn snapshot(&self) -> Arc<Snapshot> {
        Arc::clone(&self.current.read().unwrap_or_else(|e| e.into_inner()))
    }

    /// Re-walks the vault, reloads the definition, and swaps the snapshot.
    /// An invalid definition keeps the previous one, so a bad edit to
    /// `.kb/` never takes the server down. Blocking: tens of milliseconds.
    pub fn rebuild(&self) {
        let _guard = self.rebuilding.lock().unwrap_or_else(|e| e.into_inner());
        let started = Instant::now();
        let framework = Framework::load(&self.root).unwrap_or_else(|e| {
            tracing::error!(error = %e, "framework definition invalid; keeping the previous one");
            metrics::counter!("kbmcp_framework_reload_failures_total").increment(1);
            self.snapshot().framework.clone()
        });
        let snapshot = Snapshot::build(&self.root, framework);
        log_built(&snapshot, Some(started));
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(snapshot);
    }

    /// [`Self::rebuild`] off the async runtime's worker threads.
    pub async fn rebuild_async(self: &Arc<Self>) {
        let kb = Arc::clone(self);
        if let Err(e) = tokio::task::spawn_blocking(move || kb.rebuild()).await {
            tracing::error!(error = %e, "kb rebuild task failed");
        }
    }
}

fn log_built(s: &Snapshot, started: Option<Instant>) {
    let stats = s.index.stats();
    metrics::gauge!("kbmcp_index_entities").set(stats.docs as f64);
    metrics::gauge!("kbmcp_index_sections").set(stats.sections as f64);
    tracing::debug!(
        docs = stats.docs,
        sections = stats.sections,
        build_ms = stats.build.as_millis() as u64,
        total_ms = started.map(|t| t.elapsed().as_millis() as u64),
        "kb index built"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    use sklad_framework::DEFINITION;

    fn vault(definition: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".kb")).unwrap();
        std::fs::write(dir.path().join(DEFINITION), definition).unwrap();
        dir
    }

    #[test]
    fn settings_come_from_the_loaded_definition() {
        let dir = vault(
            "version = 1\n[archive]\nprefix = \"old/\"\n\
             [tasks]\nmarkers = { \" \" = \"open\" }\nopen = [\"open\"]\n\
             [tasks.fields]\npriority = { type = \"enum\", values = [\"hi\", \"lo\"], syntax = [\"@p({})\"] }\n",
        );
        let s = Kb::load(dir.path()).unwrap().snapshot().settings.clone();
        assert_eq!(s.archive.as_deref(), Some("old"));
        assert_eq!(s.archived("a/b.md").as_deref(), Some("old/a/b.md"));
        assert_eq!(s.templates, ".kb/templates");
        assert_eq!(s.open_states, ["open"]);
        assert_eq!(s.priority_rank(Some("lo")), 1);
        assert_eq!(s.priority_rank(None), usize::MAX);
    }

    /// Frontmatter JSON cannot hold (a YAML map keyed by a list) must not
    /// keep the file out of the snapshot or the search.
    #[test]
    fn a_file_with_unrepresentable_frontmatter_stays_indexed() {
        let dir = vault("version = 1\n");
        std::fs::write(
            dir.path().join("odd.md"),
            "---\n? [a, b]\n: value\ntitle: x\n---\n# Odd note\n\nzanzibar\n",
        )
        .unwrap();
        // A template-shaped value YAML reads as a nested flow mapping.
        std::fs::write(
            dir.path().join("templated.md"),
            "---\ncreated: {{date:YYYY-MM-DD}}\n---\n\n# Templated\n",
        )
        .unwrap();
        let kb = Kb::load(dir.path()).unwrap();
        let s = kb.snapshot();
        assert!(s.doc("odd.md").is_some());
        assert!(s.doc("templated.md").is_some());
        let hits = s
            .index
            .search(&sklad_retrieval::SearchQuery {
                text: "zanzibar".to_owned(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(hits.len(), 1);
    }

    #[test]
    fn load_names_the_missing_definition() {
        let dir = tempfile::tempdir().unwrap();
        let err = Kb::load(dir.path()).err().unwrap().to_string();
        assert!(err.contains(DEFINITION), "{err}");
    }

    #[test]
    fn rebuild_sees_new_files_and_keeps_a_valid_definition() {
        let dir = vault("version = 1\n");
        let kb = Kb::load(dir.path()).unwrap();
        assert!(kb.snapshot().doc("a.md").is_none());

        std::fs::write(dir.path().join("a.md"), "# A\n").unwrap();
        std::fs::write(dir.path().join(DEFINITION), "version = [").unwrap();
        kb.rebuild();
        let s = kb.snapshot();
        assert_eq!(s.doc("a.md").map(|d| d.title.as_str()), Some("A"));
        assert!(s.mtime("a.md") > 0);
    }

    /// `is_excluded` and the walk agree for every exclude form the
    /// definition accepts (`dir/` it refuses): a path is
    /// listed exactly when it is not excluded, and a new path under an
    /// excluded directory is excluded too.
    #[test]
    fn exclusion_agrees_with_the_walk() {
        let dir = vault(
            "version = 1\n[vault]\nexclude = [\"ext/private\", \"ext/p3/**\", \
             \"**/deep\", \"**/*secrets*\", \"*.tmp.md\", \"notes/*.draft.md\"]\n",
        );
        let files = [
            "ext/private/a.md",
            "ext/private/sub/b.md",
            "ext/privateer.md",
            "ext/p3/a.md",
            "ext/p3.md",
            "x/deep/a.md",
            "deep/a.md",
            "deeper/a.md",
            "y/mysecrets/a.md",
            "y/a-secrets.md",
            "a.tmp.md",
            "z/a.tmp.md",
            "notes/a.draft.md",
            "notes/sub/a.draft.md",
            "keep.md",
            "ext/keep.md",
        ];
        for f in files {
            let path = dir.path().join(f);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "# x\n").unwrap();
        }
        let s = Kb::load(dir.path()).unwrap().snapshot();
        for f in files {
            assert_eq!(s.has_file(f), !s.is_excluded(f), "{f}");
        }
        assert!(s.has_file("ext/privateer.md") && s.has_file("z/a.tmp.md"));
        assert!(!s.has_file("ext/private/a.md") && !s.has_file("y/a-secrets.md"));
        for new in [
            "ext/private/leak.md",
            "ext/private/sub/leak.md",
            "x/deep/new/n.md",
        ] {
            assert!(s.is_excluded(new), "{new}");
        }
    }
}
