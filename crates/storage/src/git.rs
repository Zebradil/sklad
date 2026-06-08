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
    /// index-lock failures when multiple kb-mcp instances target the same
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

    /// True if the working tree has no uncommitted changes for `file_rel`.
    /// Defensive only — not load-bearing in the pipeline.
    pub fn status_clean_for(&self, file_rel: &Path) -> bool {
        let mut opts = git2::StatusOptions::new();
        opts.pathspec(file_rel);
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
        let sig = Signature::now("kb-mcp", "noreply@example.com").unwrap();
        let oid = repo
            .commit_change(Path::new("hello.md"), "init", &sig)
            .unwrap();
        assert_ne!(oid, Oid::zero());
    }

    #[test]
    fn commit_deletion_removes_path_from_tree() {
        let dir = TempDir::new().unwrap();
        let repo = Repo::open_or_init(dir.path()).unwrap();
        let file_rel = Path::new("to-delete.md");
        let file_abs = dir.path().join(file_rel);
        let sig = Signature::now("kb-mcp", "noreply@example.com").unwrap();

        // Add the file and commit it.
        std::fs::write(&file_abs, "content\n").unwrap();
        repo.commit_change(file_rel, "add", &sig).unwrap();

        // Delete the file from disk, then commit the deletion.
        std::fs::remove_file(&file_abs).unwrap();
        let del_oid = repo.commit_change(file_rel, "delete", &sig).unwrap();
        assert_ne!(del_oid, Oid::zero());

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
