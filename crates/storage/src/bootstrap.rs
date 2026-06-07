//! KB project readiness: the set of requirements a directory must satisfy
//! before the server will operate on it, plus an idempotent initializer.
//!
//! The server validates these at boot (read-only [`check`]) and refuses to
//! start if any are unmet, instructing the operator to run `kb-mcp init`
//! (which calls [`init`]). The requirement list is intentionally data-driven
//! so new requirements can be added in one place.

use std::path::Path;

use git2::{Repository, Signature};

use crate::git::Repo;

/// Directories the write pipeline expects to exist before tools can create
/// files under them (the pipeline requires a target's parent to exist).
const REQUIRED_DIRS: &[&str] = &["journal", "projects", "inbox", "templates"];

/// Patterns the KB `.gitignore` must contain so the write pipeline's sidecar
/// marker files never appear as untracked noise or get swept into `git add`.
/// See `write.rs`: `.kbmcp.lock.<name>` advisory locks and
/// `.kbmcp.tmp.<stem>.<pid>.<uid>` atomic-write temp files.
const GITIGNORE_PATTERNS: &[&str] = &[".kbmcp.lock.*", ".kbmcp.tmp.*"];

#[derive(Debug, thiserror::Error)]
pub enum BootstrapError {
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("git: {0}")]
    Git(#[from] crate::git::GitError),
    #[error("git2: {0}")]
    Git2(#[from] git2::Error),
}

/// Outcome of evaluating a single requirement.
enum Status {
    /// The requirement is satisfied.
    Ok,
    /// The requirement is unmet; the string describes what is missing.
    Missing(String),
}

/// One readiness requirement: how to check it and how to fix it. `fix` is
/// idempotent — calling it when already satisfied is a no-op.
struct Requirement {
    name: &'static str,
    check: fn(&Path) -> Status,
    fix: fn(&Path) -> Result<(), BootstrapError>,
}

const REQUIREMENTS: &[Requirement] = &[
    Requirement {
        name: "git repository",
        check: check_git_repo,
        fix: fix_git_repo,
    },
    Requirement {
        name: "required directories",
        check: check_dirs,
        fix: fix_dirs,
    },
    Requirement {
        name: ".gitignore patterns",
        check: check_gitignore,
        fix: fix_gitignore,
    },
];

/// Evaluate every requirement against `root` without mutating anything.
/// Returns a human-readable description for each unmet requirement; an empty
/// vec means the project is ready.
pub fn check(root: &Path) -> Vec<String> {
    REQUIREMENTS
        .iter()
        .filter_map(|r| match (r.check)(root) {
            Status::Ok => None,
            Status::Missing(detail) => Some(detail),
        })
        .collect()
}

/// Apply fixes for any unmet requirements, then commit `.gitignore` so the
/// repo has a clean baseline. Idempotent: a second call on a ready project
/// reports no actions. Returns a human-readable line per action taken.
pub fn init(root: &Path) -> Result<Vec<String>, BootstrapError> {
    let mut actions = Vec::new();
    for r in REQUIREMENTS {
        if let Status::Missing(detail) = (r.check)(root) {
            (r.fix)(root)?;
            actions.push(format!("{}: {detail}", r.name));
        }
    }

    // Commit .gitignore if it is new or modified relative to HEAD. Empty
    // directories are intentionally not committed — git does not track them
    // and only their on-disk existence matters to the write pipeline.
    if commit_gitignore_if_changed(root)? {
        actions.push(".gitignore: committed".to_owned());
    }

    Ok(actions)
}

fn check_git_repo(root: &Path) -> Status {
    match Repository::open(root) {
        Ok(_) => Status::Ok,
        Err(_) => Status::Missing("not a git repository".to_owned()),
    }
}

fn fix_git_repo(root: &Path) -> Result<(), BootstrapError> {
    Repository::init(root)?;
    Ok(())
}

fn check_dirs(root: &Path) -> Status {
    let missing: Vec<&str> = REQUIRED_DIRS
        .iter()
        .copied()
        .filter(|d| !root.join(d).is_dir())
        .collect();
    if missing.is_empty() {
        Status::Ok
    } else {
        Status::Missing(format!("missing directories: {}", missing.join(", ")))
    }
}

fn fix_dirs(root: &Path) -> Result<(), BootstrapError> {
    for d in REQUIRED_DIRS {
        std::fs::create_dir_all(root.join(d))?;
    }
    Ok(())
}

fn check_gitignore(root: &Path) -> Status {
    let existing = read_gitignore_lines(root);
    let missing: Vec<&str> = GITIGNORE_PATTERNS
        .iter()
        .copied()
        .filter(|p| !existing.iter().any(|l| l == p))
        .collect();
    if missing.is_empty() {
        Status::Ok
    } else {
        Status::Missing(format!(
            ".gitignore missing patterns: {}",
            missing.join(", ")
        ))
    }
}

/// Append the missing patterns to `.gitignore` without clobbering existing
/// content. Existing lines are preserved; only patterns not already present
/// (line-exact match) are added.
fn fix_gitignore(root: &Path) -> Result<(), BootstrapError> {
    let path = root.join(".gitignore");
    let mut content = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };

    let existing: Vec<&str> = content.lines().map(str::trim).collect();
    let to_add: Vec<&str> = GITIGNORE_PATTERNS
        .iter()
        .copied()
        .filter(|p| !existing.iter().any(|l| l == p))
        .collect();
    if to_add.is_empty() {
        return Ok(());
    }

    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    if content.is_empty() {
        content.push_str("# kb-mcp sidecar files (managed by `kb-mcp init`)\n");
    }
    for p in to_add {
        content.push_str(p);
        content.push('\n');
    }
    std::fs::write(&path, content)?;
    Ok(())
}

fn read_gitignore_lines(root: &Path) -> Vec<String> {
    match std::fs::read_to_string(root.join(".gitignore")) {
        Ok(s) => s.lines().map(|l| l.trim().to_owned()).collect(),
        Err(_) => Vec::new(),
    }
}

/// Stage and commit `.gitignore` if it differs from what is committed at HEAD
/// (or is not yet tracked). Returns whether a commit was made.
fn commit_gitignore_if_changed(root: &Path) -> Result<bool, BootstrapError> {
    let repo = Repo::open_or_init(root)?;
    let rel = Path::new(".gitignore");
    if !root.join(rel).exists() {
        return Ok(false);
    }
    if repo.status_clean_for(rel) {
        return Ok(false);
    }
    let sig = Signature::now("kb-mcp", "noreply@kb-mcp.local")?;
    repo.commit_change(rel, "chore: kb-mcp init (.gitignore)", &sig)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn check_reports_all_unmet_on_empty_dir() {
        let dir = tmp();
        let unmet = check(dir.path());
        assert_eq!(
            unmet.len(),
            REQUIREMENTS.len(),
            "all requirements unmet: {unmet:?}"
        );
    }

    #[test]
    fn init_makes_check_pass_and_is_idempotent() {
        let dir = tmp();
        let actions = init(dir.path()).unwrap();
        assert!(!actions.is_empty());
        assert!(check(dir.path()).is_empty(), "ready after init");

        // Second run is a no-op.
        let again = init(dir.path()).unwrap();
        assert!(again.is_empty(), "idempotent, got: {again:?}");
    }

    #[test]
    fn init_creates_required_dirs_and_repo() {
        let dir = tmp();
        init(dir.path()).unwrap();
        assert!(Repository::open(dir.path()).is_ok());
        for d in REQUIRED_DIRS {
            assert!(dir.path().join(d).is_dir(), "{d} created");
        }
    }

    #[test]
    fn gitignore_append_preserves_custom_lines_and_no_duplicates() {
        let dir = tmp();
        std::fs::write(dir.path().join(".gitignore"), "# custom\n*.log\n").unwrap();

        fix_gitignore(dir.path()).unwrap();
        let content = std::fs::read_to_string(dir.path().join(".gitignore")).unwrap();
        assert!(content.contains("# custom"), "preserves custom comment");
        assert!(content.contains("*.log"), "preserves custom pattern");
        for p in GITIGNORE_PATTERNS {
            assert!(content.contains(p), "adds {p}");
        }

        // Re-running adds nothing.
        fix_gitignore(dir.path()).unwrap();
        let after = std::fs::read_to_string(dir.path().join(".gitignore")).unwrap();
        assert_eq!(content, after, "no duplicate patterns on re-run");
    }

    #[test]
    fn init_commits_gitignore_clean_tree() {
        let dir = tmp();
        init(dir.path()).unwrap();
        let repo = Repo::open_or_init(dir.path()).unwrap();
        assert!(
            repo.status_clean_for(Path::new(".gitignore")),
            ".gitignore committed, tree clean for it"
        );
    }
}
