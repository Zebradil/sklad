use std::path::{Path, PathBuf};
use std::time::Duration;

use git2::{ObjectType, Oid, Repository, Signature};

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("git2: {0}")]
    Git(#[from] git2::Error),
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid path for repository operation: {0}")]
    InvalidPath(String),
}

pub struct Repo {
    inner: Repository,
    workdir: PathBuf,
}

/// One commit's metadata, as returned by [`Repo::log`].
#[derive(Debug, Clone)]
pub struct CommitInfo {
    pub sha: String,
    pub short_sha: String,
    pub author: String,
    pub email: String,
    pub time_iso: String,
    pub summary: String,
    pub message: String,
}

/// Render a git commit time (seconds since epoch, with tz offset) as RFC 3339
/// in UTC. Offset is folded into the instant so the result is unambiguous.
fn commit_time_to_iso(when: git2::Time) -> String {
    jiff::Timestamp::from_second(when.seconds())
        .map(|t| t.to_string())
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned())
}

impl Repo {
    /// Open an existing git repository at `root`. If `root` is not a repo, a
    /// new one is initialized in place (so a freshly mounted KB volume becomes
    /// versioned automatically on first boot).
    pub fn open_or_init(root: &Path) -> Result<Self, GitError> {
        let inner = match Repository::open(root) {
            Ok(r) => r,
            Err(e)
                if e.code() == git2::ErrorCode::NotFound
                    || e.class() == git2::ErrorClass::Repository =>
            {
                Repository::init(root)?
            }
            Err(e) => return Err(e.into()),
        };
        let workdir = inner
            .workdir()
            .ok_or_else(|| GitError::InvalidPath("bare repo not supported".into()))?
            .to_path_buf();
        Ok(Self { inner, workdir })
    }

    /// Open an existing git repository at `root`. Unlike [`Self::open_or_init`]
    /// this does not create one — callers that require an already-initialized
    /// project (e.g. the server boot path, gated by
    /// [`crate::bootstrap::check`]) use this so a missing repo surfaces as an
    /// error instead of being silently initialized.
    pub fn open(root: &Path) -> Result<Self, GitError> {
        let inner = Repository::open(root)?;
        let workdir = inner
            .workdir()
            .ok_or_else(|| GitError::InvalidPath("bare repo not supported".into()))?
            .to_path_buf();
        Ok(Self { inner, workdir })
    }

    pub fn workdir(&self) -> &Path {
        &self.workdir
    }

    /// Compute the git blob SHA-1 of arbitrary content (no I/O).
    pub fn compute_blob_sha(content: &[u8]) -> Result<String, GitError> {
        let oid = Oid::hash_object(ObjectType::Blob, content)?;
        Ok(oid.to_string())
    }

    /// Stage a single relative path and create a commit. Creates an initial
    /// commit on an empty repo if necessary. Returns the new commit oid.
    ///
    /// Retries with exponential backoff when `git2::ErrorCode::Locked` is
    /// returned (index or ref lock held by another process), preventing
    /// index-lock failures when multiple sklad instances target the same
    /// repository.
    pub fn commit_change(
        &self,
        file_rel: &Path,
        message: &str,
        signature: &Signature<'_>,
    ) -> Result<Oid, GitError> {
        if file_rel.is_absolute()
            || file_rel.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir | std::path::Component::Prefix(_)
                )
            })
        {
            return Err(GitError::InvalidPath(format!(
                "path must be clean and relative: {}",
                file_rel.display()
            )));
        }
        const MAX_ATTEMPTS: u32 = 6;
        let mut delay = Duration::from_millis(20);
        for attempt in 0..MAX_ATTEMPTS {
            match self.try_commit_change(file_rel, message, signature) {
                Ok(oid) => return Ok(oid),
                Err(GitError::Git(e))
                    if attempt < MAX_ATTEMPTS - 1 && e.code() == git2::ErrorCode::Locked =>
                {
                    std::thread::sleep(delay);
                    delay = (delay * 2).min(Duration::from_millis(500));
                }
                Err(e) => return Err(e),
            }
        }
        unreachable!()
    }

    fn try_commit_change(
        &self,
        file_rel: &Path,
        message: &str,
        signature: &Signature<'_>,
    ) -> Result<Oid, GitError> {
        let mut index = self.inner.index()?;
        // Force-read from disk so retries (and the first attempt) always see
        // other processes' recent commits rather than a stale in-memory cache.
        index.read(true)?;
        // Use exact-path staging to avoid pathspec glob expansion on filenames
        // containing metacharacters (* ? [ ]).
        if self.workdir.join(file_rel).exists() {
            index.add_path(file_rel)?;
        } else {
            index.remove_path(file_rel)?;
        }
        index.write()?;

        let tree_oid = index.write_tree()?;
        let tree = self.inner.find_tree(tree_oid)?;

        let parent_commit = match self.inner.head() {
            Ok(head) => Some(head.peel_to_commit()?),
            Err(e)
                if e.code() == git2::ErrorCode::UnbornBranch
                    || e.code() == git2::ErrorCode::NotFound =>
            {
                None
            }
            Err(e) => return Err(e.into()),
        };
        let parents: Vec<&git2::Commit> = parent_commit.iter().collect();

        let commit_oid =
            self.inner
                .commit(Some("HEAD"), signature, signature, message, &tree, &parents)?;
        Ok(commit_oid)
    }

    /// Path to the repository's git directory (the `.git` folder for a normal
    /// checkout). Used by auto-pull to probe for a stuck `rebase-merge` /
    /// `rebase-apply` state after a failed `rebase --abort`.
    pub fn git_dir(&self) -> &Path {
        self.inner.path()
    }

    /// Current `HEAD` commit oid, or `None` on an unborn branch (empty repo).
    /// Used by the auto-pull task to detect whether a fetch+integrate moved
    /// the branch (and therefore whether a reindex + push is warranted).
    pub fn head_oid(&self) -> Result<Option<Oid>, GitError> {
        match self.inner.head() {
            Ok(head) => Ok(Some(head.peel_to_commit()?.id())),
            Err(e)
                if e.code() == git2::ErrorCode::UnbornBranch
                    || e.code() == git2::ErrorCode::NotFound =>
            {
                Ok(None)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Walk commit history from `HEAD`, newest first, returning up to `limit`
    /// commits. When `path_filter` is `Some`, only commits that touched that
    /// path (added/modified/deleted it relative to their first parent) are
    /// included. A commit whose every change is a path `hidden` accepts is
    /// left out, so its message never surfaces. At most `max_examined`
    /// commits are looked at; the flag says the walk stopped there before
    /// `limit` was reached. Empty on an unborn branch (empty repo).
    pub fn log(
        &self,
        limit: usize,
        path_filter: Option<&Path>,
        hidden: &dyn Fn(&str) -> bool,
        max_examined: usize,
    ) -> Result<(Vec<CommitInfo>, bool), GitError> {
        if self.head_oid()?.is_none() {
            return Ok((Vec::new(), false));
        }
        let mut walk = self.inner.revwalk()?;
        walk.push_head()?;
        walk.set_sorting(git2::Sort::TIME)?;

        let mut out = Vec::with_capacity(limit.min(64));
        for (examined, oid_res) in walk.enumerate() {
            if out.len() >= limit {
                break;
            }
            if examined == max_examined {
                return Ok((out, true));
            }
            let oid = oid_res?;
            let commit = self.inner.find_commit(oid)?;

            let paths = self.changed_paths(&commit, path_filter)?;
            let visible = paths.iter().any(|p| !hidden(p));
            if (path_filter.is_some() || !paths.is_empty()) && !visible {
                continue;
            }

            let sha = oid.to_string();
            let author = commit.author();
            let when = commit.time();
            out.push(CommitInfo {
                short_sha: sha.chars().take(12).collect(),
                sha,
                author: author.name().unwrap_or("").to_owned(),
                email: author.email().unwrap_or("").to_owned(),
                time_iso: commit_time_to_iso(when),
                summary: commit.summary().ok().flatten().unwrap_or("").to_owned(),
                message: commit.message().ok().unwrap_or("").to_owned(),
            });
        }
        Ok((out, false))
    }

    /// The paths `commit` changed relative to its first parent (or, for a
    /// root commit, every path in its tree), within `filter` when given.
    fn changed_paths(
        &self,
        commit: &git2::Commit<'_>,
        filter: Option<&Path>,
    ) -> Result<Vec<String>, GitError> {
        let tree = commit.tree()?;
        let parent_tree = match commit.parent(0) {
            Ok(parent) => Some(parent.tree()?),
            Err(_) => None,
        };
        let mut opts = git2::DiffOptions::new();
        if let Some(path) = filter {
            opts.pathspec(path)?;
        }
        let diff =
            self.inner
                .diff_tree_to_tree(parent_tree.as_ref(), Some(&tree), Some(&mut opts))?;
        Ok(diff
            .deltas()
            .flat_map(|d| [d.old_file().path(), d.new_file().path()])
            .flatten()
            .filter_map(|p| p.to_str())
            .map(|p| p.replace('\\', "/"))
            .collect())
    }

    /// True if the working tree has no uncommitted changes for `file_rel`.
    /// Defensive only — not load-bearing in the pipeline.
    pub fn status_clean_for(&self, file_rel: &Path) -> bool {
        let mut opts = git2::StatusOptions::new();
        if opts.pathspec(file_rel).is_err() {
            return false;
        }
        opts.include_ignored(false).include_untracked(true);
        match self.inner.statuses(Some(&mut opts)) {
            Ok(s) => s.is_empty(),
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn blob_sha_matches_git_object_id() {
        let content = b"hello\n";
        let sha = Repo::compute_blob_sha(content).unwrap();
        // `git hash-object` of "hello\n" is ce013625030ba8dba906f756967f9e9ca394464a
        assert_eq!(sha, "ce013625030ba8dba906f756967f9e9ca394464a");
    }

    #[test]
    fn init_and_commit() {
        let dir = TempDir::new().unwrap();
        let repo = Repo::open_or_init(dir.path()).unwrap();
        let file = dir.path().join("hello.md");
        std::fs::write(&file, "# hi\n").unwrap();
        let sig = Signature::now("sklad", "noreply@example.com").unwrap();
        let oid = repo
            .commit_change(Path::new("hello.md"), "init", &sig)
            .unwrap();
        assert_ne!(oid, Oid::ZERO_SHA1);
    }

    #[test]
    fn log_returns_commits_newest_first_with_path_filter() {
        let dir = TempDir::new().unwrap();
        let repo = Repo::open_or_init(dir.path()).unwrap();
        let sig = Signature::now("sklad", "noreply@example.com").unwrap();

        std::fs::write(dir.path().join("a.md"), "a1\n").unwrap();
        repo.commit_change(Path::new("a.md"), "add a", &sig)
            .unwrap();
        std::fs::write(dir.path().join("b.md"), "b1\n").unwrap();
        repo.commit_change(Path::new("b.md"), "add b", &sig)
            .unwrap();

        // Unfiltered: newest first.
        let all = repo.log(10, None, &|_| false, 100).unwrap().0;
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].summary, "add b");
        assert_eq!(all[1].summary, "add a");
        assert_eq!(all[0].sha.len(), 40);
        assert_eq!(all[0].short_sha.len(), 12);

        // Path-filtered: only the commit that touched a.md.
        let only_a = repo
            .log(10, Some(Path::new("a.md")), &|_| false, 100)
            .unwrap()
            .0;
        assert_eq!(only_a.len(), 1);
        assert_eq!(only_a[0].summary, "add a");

        // limit is honored.
        assert_eq!(repo.log(1, None, &|_| false, 100).unwrap().0.len(), 1);

        // A commit that only changed hidden paths is left out, filtered or not.
        let hide_b = |p: &str| p == "b.md";
        let visible = repo.log(10, None, &hide_b, 100).unwrap().0;
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].summary, "add a");
        let (filtered, _) = repo.log(10, Some(Path::new("b.md")), &hide_b, 100).unwrap();
        assert!(filtered.is_empty());

        // The walk stops after `max_examined` commits and says so.
        let (seen, truncated) = repo.log(10, None, &hide_b, 1).unwrap();
        assert!(seen.is_empty() && truncated);
        let (seen, truncated) = repo.log(1, None, &|_| false, 1).unwrap();
        assert_eq!(seen.len(), 1);
        assert!(!truncated);
    }

    #[test]
    fn log_on_empty_repo_is_empty() {
        let dir = TempDir::new().unwrap();
        let repo = Repo::open_or_init(dir.path()).unwrap();
        assert!(repo.log(10, None, &|_| false, 100).unwrap().0.is_empty());
    }

    #[test]
    fn commit_deletion_removes_path_from_tree() {
        let dir = TempDir::new().unwrap();
        let repo = Repo::open_or_init(dir.path()).unwrap();
        let file_rel = Path::new("to-delete.md");
        let file_abs = dir.path().join(file_rel);
        let sig = Signature::now("sklad", "noreply@example.com").unwrap();

        // Add the file and commit it.
        std::fs::write(&file_abs, "content\n").unwrap();
        repo.commit_change(file_rel, "add", &sig).unwrap();

        // Delete the file from disk, then commit the deletion.
        std::fs::remove_file(&file_abs).unwrap();
        let del_oid = repo.commit_change(file_rel, "delete", &sig).unwrap();
        assert_ne!(del_oid, Oid::ZERO_SHA1);

        // The HEAD tree must no longer contain the path.
        let repo_inner = git2::Repository::open(dir.path()).unwrap();
        let head_commit = repo_inner.head().unwrap().peel_to_commit().unwrap();
        let tree = head_commit.tree().unwrap();
        assert!(
            tree.get_path(file_rel).is_err(),
            "deleted path should not appear in HEAD tree"
        );

        // status_clean_for should report clean.
        assert!(repo.status_clean_for(file_rel));
    }
}
