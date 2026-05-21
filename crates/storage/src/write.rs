use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use fs2::FileExt;
use git2::Signature;
use kbmcp_auth::TokenIdentity;
use kbmcp_domain::policy::{self, Category, PolicyConfig, Regex, Severity};

use crate::diff;
use crate::fs::{PathError, Root};
use crate::git::{GitError, Repo};
use crate::index::Index;
use crate::parse_file;

#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    #[error("path denied: {0}")]
    PathDenied(String),
    #[error("file not found: {0}")]
    NotFound(String),
    #[error("optimistic concurrency conflict")]
    Conflict { current_sha: String },
    #[error("policy violation in {category}")]
    PolicyViolation {
        category: String,
        line_no: usize,
        redacted_excerpt: String,
    },
    #[error("mutation error: {0}")]
    Mutation(String),
    #[error("internal: {0}")]
    Internal(String),
}

impl From<PathError> for WriteError {
    fn from(e: PathError) -> Self {
        match e {
            PathError::OutsideRoot | PathError::AbsolutePath => {
                WriteError::PathDenied(e.to_string())
            }
            PathError::Io(io) if io.kind() == std::io::ErrorKind::NotFound => {
                WriteError::NotFound(io.to_string())
            }
            PathError::Io(io) => WriteError::Internal(io.to_string()),
        }
    }
}

impl From<std::io::Error> for WriteError {
    fn from(e: std::io::Error) -> Self {
        WriteError::Internal(e.to_string())
    }
}

impl From<GitError> for WriteError {
    fn from(e: GitError) -> Self {
        WriteError::Internal(e.to_string())
    }
}

pub type MutationFn<'a> = Box<dyn FnOnce(&str) -> Result<String, MutationError> + Send + 'a>;

#[derive(Debug, thiserror::Error)]
#[error("mutation: {0}")]
pub struct MutationError(pub String);

pub enum Mutation<'a> {
    ReplaceContent(String),
    Apply(MutationFn<'a>),
    Create(String),
    Delete,
}

impl<'a> std::fmt::Debug for Mutation<'a> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Mutation::ReplaceContent(_) => f.write_str("ReplaceContent(..)"),
            Mutation::Apply(_) => f.write_str("Apply(<fn>)"),
            Mutation::Create(_) => f.write_str("Create(..)"),
            Mutation::Delete => f.write_str("Delete"),
        }
    }
}

pub struct WriteRequest<'a> {
    pub path: PathBuf,
    pub mutation: Mutation<'a>,
    pub expected_sha: Option<String>,
    pub dry_run: bool,
    pub tool_name: &'static str,
    pub summary: String,
    pub identity: TokenIdentity,
}

#[derive(Debug, Clone)]
pub struct WriteOutcome {
    pub new_blob_sha: String,
    pub commit_sha: Option<String>,
    pub diff: String,
    /// Relative path (forward-slash form) of the affected file. Populated for
    /// both dry-run and committed outcomes.
    pub path: String,
}

/// Subpaths under the root that the pipeline refuses to mutate.
pub const DENY_PREFIXES: &[&str] = &["templates", "archive", ".git", ".obsidian", ".trash"];

#[derive(Clone)]
pub struct WritePipeline {
    root: Root,
    repo: Arc<Mutex<Repo>>,
    index: Index,
    policy: PolicyConfig,
    policy_allowlist: Arc<Vec<Regex>>,
    author_name: String,
    author_email: String,
}

impl WritePipeline {
    pub fn new(
        root: Root,
        repo: Arc<Mutex<Repo>>,
        index: Index,
        policy: PolicyConfig,
        author_name: String,
        author_email: String,
    ) -> Self {
        let policy_allowlist = Arc::new(policy.compile_allowlist());
        Self {
            root,
            repo,
            index,
            policy,
            policy_allowlist,
            author_name,
            author_email,
        }
    }

    #[cfg(test)]
    fn path_denied(rel: &Path) -> Option<String> {
        Self::path_denied_with(rel, &[])
    }

    fn path_denied_with(rel: &Path, exempt: &[&str]) -> Option<String> {
        let s = rel.to_string_lossy().replace('\\', "/");
        for deny in DENY_PREFIXES {
            if exempt.contains(deny) {
                continue;
            }
            if s == *deny || s.starts_with(&format!("{deny}/")) {
                return Some((*deny).to_owned());
            }
        }
        None
    }

    /// Execute the request. Returns either a successful outcome or a typed
    /// error. On success a git commit is created unless `dry_run` is set or
    /// the request is a no-op (content is already identical to the new value).
    /// Variant of [`Self::execute`] that allows writes under `archive/**`.
    /// Used by `projects.update_status` (when archiving a done project) and
    /// future `archive.move` / `archive.restore` tools. All other deny
    /// prefixes (`templates/`, `.git/`, …) still apply.
    pub async fn execute_archive_create(
        &self,
        req: WriteRequest<'_>,
    ) -> Result<WriteOutcome, WriteError> {
        let started = Instant::now();
        let tool_name = req.tool_name;
        let dry_run = req.dry_run;
        let rel_str = {
            let normalized: PathBuf = req
                .path
                .components()
                .filter(|c| !matches!(c, std::path::Component::CurDir))
                .collect();
            normalized
                .to_string_lossy()
                .replace('\\', "/")
                .chars()
                .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
                .collect::<String>()
        };
        if !rel_str.starts_with("archive/") && rel_str != "archive" {
            return Err(WriteError::PathDenied(format!(
                "execute_archive_create requires a path under archive/, got: {rel_str}"
            )));
        }
        if !matches!(&req.mutation, Mutation::Create(_)) {
            return Err(WriteError::PathDenied(format!(
                "execute_archive_create only permits Create mutations, got: {:?}",
                &req.mutation
            )));
        }
        let res = self.execute_inner_with(req, &["archive"]).await;
        match &res {
            Ok(out) => {
                tracing::info!(
                    outcome = "ok",
                    path = %out.path,
                    tool = %tool_name,
                    commit_sha = out.commit_sha.as_deref().unwrap_or(""),
                    dry_run,
                    duration_ms = started.elapsed().as_millis() as u64,
                    "write pipeline ok (archive)"
                );
            }
            Err(e) => {
                let (kind, conflict, policy_hit) = match e {
                    WriteError::Conflict { .. } => ("conflict", true, None),
                    WriteError::PolicyViolation { category, .. } => {
                        ("policy", false, Some(category.as_str()))
                    }
                    WriteError::PathDenied(_) => ("path_denied", false, None),
                    WriteError::NotFound(_) => ("not_found", false, None),
                    WriteError::Mutation(_) => ("mutation", false, None),
                    WriteError::Internal(_) => ("internal", false, None),
                };
                tracing::warn!(
                    outcome = kind,
                    path = %rel_str,
                    tool = %tool_name,
                    dry_run,
                    conflict,
                    policy_hit = policy_hit.unwrap_or(""),
                    duration_ms = started.elapsed().as_millis() as u64,
                    error = %e,
                    "write pipeline err (archive)"
                );
            }
        }
        res
    }

    pub async fn execute(&self, req: WriteRequest<'_>) -> Result<WriteOutcome, WriteError> {
        let started = Instant::now();
        // Normalize the path the same way execute_inner does so that error
        // logs reflect the effective path, not the raw caller-supplied one.
        let rel_str = {
            let normalized: PathBuf = req
                .path
                .components()
                .filter(|c| !matches!(c, std::path::Component::CurDir))
                .collect();
            normalized
                .to_string_lossy()
                .replace('\\', "/")
                .chars()
                .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
                .collect::<String>()
        };
        let tool_name = req.tool_name;
        let dry_run = req.dry_run;
        let res = self.execute_inner_with(req, &[]).await;
        match &res {
            Ok(out) => {
                tracing::info!(
                    outcome = "ok",
                    path = %out.path,
                    tool = %tool_name,
                    commit_sha = out.commit_sha.as_deref().unwrap_or(""),
                    dry_run,
                    duration_ms = started.elapsed().as_millis() as u64,
                    "write pipeline ok"
                );
            }
            Err(e) => {
                let (kind, conflict, policy_hit) = match e {
                    WriteError::Conflict { .. } => ("conflict", true, None),
                    WriteError::PolicyViolation { category, .. } => {
                        ("policy", false, Some(category.as_str()))
                    }
                    WriteError::PathDenied(_) => ("path_denied", false, None),
                    WriteError::NotFound(_) => ("not_found", false, None),
                    WriteError::Mutation(_) => ("mutation", false, None),
                    WriteError::Internal(_) => ("internal", false, None),
                };
                tracing::warn!(
                    outcome = kind,
                    path = %rel_str,
                    tool = %tool_name,
                    dry_run,
                    conflict,
                    policy_hit = policy_hit.unwrap_or(""),
                    duration_ms = started.elapsed().as_millis() as u64,
                    error = %e,
                    "write pipeline err"
                );
            }
        }
        res
    }

    async fn execute_inner_with(
        &self,
        req: WriteRequest<'_>,
        deny_exempt: &[&str],
    ) -> Result<WriteOutcome, WriteError> {
        // Step 1: path policy.
        // Strip `.` (CurDir) components before the deny-prefix check so that
        // a path like `./templates/x.md` is treated identically to
        // `templates/x.md` and cannot bypass the deny list.
        let normalized: PathBuf = req
            .path
            .components()
            .filter(|c| !matches!(c, std::path::Component::CurDir))
            .collect();
        let rel_str = normalized.to_string_lossy().replace('\\', "/");
        if rel_str.chars().any(|c| c.is_control()) {
            return Err(WriteError::PathDenied(
                "path contains control characters".into(),
            ));
        }
        if let Some(deny) = Self::path_denied_with(&normalized, deny_exempt) {
            return Err(WriteError::PathDenied(format!(
                "writes to {deny}/** are not allowed"
            )));
        }

        let is_create = matches!(&req.mutation, Mutation::Create(_));

        // For dry-run Creates the parent directory may not exist yet — the
        // tool creates it for real runs but skips that step on dry_run.
        // Resolve the path without requiring the parent to canonicalize, skip
        // all locking and I/O, and return the dry-run outcome directly.
        if req.dry_run && is_create {
            let abs_path = self.root.path().join(&normalized);
            if abs_path == self.root.path() {
                return Err(WriteError::PathDenied(
                    "path resolves to the KB root; writes to the root directory are not allowed"
                        .into(),
                ));
            }
            let new_content = match req.mutation {
                Mutation::Create(s) => s,
                _ => unreachable!(),
            };
            let changed = diff::changed_line_nos("", &new_content);
            if !changed.is_empty() {
                let hits = policy::scan_with_allowlist(
                    &new_content,
                    &changed,
                    &self.policy,
                    &self.policy_allowlist,
                );
                if let Some(blocking) = hits
                    .iter()
                    .find(|h| matches!(h.severity, Severity::Block))
                    .cloned()
                {
                    return Err(WriteError::PolicyViolation {
                        category: category_name(blocking.category).to_owned(),
                        line_no: blocking.line_no,
                        redacted_excerpt: blocking.redacted_excerpt,
                    });
                }
            }
            let diff_text = diff::unified(
                "",
                &new_content,
                &rel_str,
                diff::DEFAULT_CONTEXT_LINES,
                diff::DEFAULT_MAX_LINES,
            );
            let new_blob_sha = Repo::compute_blob_sha(new_content.as_bytes())?;
            return Ok(WriteOutcome {
                new_blob_sha,
                commit_sha: None,
                diff: diff_text,
                path: rel_str,
            });
        }

        let abs_path = if is_create {
            match self.root.resolve_for_write(&rel_str) {
                Ok(p) => p,
                Err(PathError::Io(io)) if io.kind() == std::io::ErrorKind::NotFound => {
                    return Err(WriteError::NotFound(rel_str.clone()));
                }
                Err(e) => return Err(e.into()),
            }
        } else {
            match self.root.resolve(&rel_str) {
                Ok(p) => p,
                Err(PathError::Io(io)) if io.kind() == std::io::ErrorKind::NotFound => {
                    return Err(WriteError::NotFound(rel_str.clone()));
                }
                Err(e) => return Err(e.into()),
            }
        };

        // Reject paths that resolve to the KB root itself (e.g. "" or ".").
        // Without this guard, abs_path.parent() for the lock marker would
        // point to the parent of the root — outside the knowledge base.
        if abs_path == self.root.path() {
            return Err(WriteError::PathDenied(
                "path resolves to the KB root; writes to the root directory are not allowed".into(),
            ));
        }

        // Reject directory targets (e.g. a path like "projects/" that resolves
        // to a directory). Without this guard the pipeline proceeds, creates a
        // lock marker, and then fails with an opaque OS error when it tries to
        // read or write the directory as a file.
        if abs_path.is_dir() {
            return Err(WriteError::PathDenied(
                "path resolves to a directory; only file paths are allowed".into(),
            ));
        }

        // Re-check deny prefixes against the canonicalized path to prevent
        // symlink-based bypass: a caller-supplied path may look allowed but
        // resolve (via symlinks) into a denied prefix.
        // Also reject paths that traverse a symlink: if the canonical relative
        // path differs from what the caller supplied, disk mutations would
        // target a different file than what gets staged/committed in git.
        if let Some(canonical_rel) = self.root.relative(&abs_path) {
            if let Some(deny) = Self::path_denied_with(&canonical_rel, deny_exempt) {
                return Err(WriteError::PathDenied(format!(
                    "writes to {deny}/** are not allowed"
                )));
            }
            if canonical_rel != normalized {
                return Err(WriteError::PathDenied(
                    "path traverses a symlink; use the canonical path instead".into(),
                ));
            }
        }

        // Step 2: acquire per-file advisory lock.
        // Always lock a sibling marker file derived from the target path so
        // that Create and non-Create operations on the same file contend on
        // the same lock for the full pipeline duration, preventing races where
        // a Create completes on disk but a concurrent Replace/Delete/Apply
        // acquires a different lock object.
        let lock_path = {
            let parent = abs_path
                .parent()
                .ok_or_else(|| WriteError::Internal("no parent for lock".into()))?;
            if !parent.exists() {
                return Err(WriteError::NotFound(rel_str.clone()));
            }
            parent.join(format!(
                ".kbmcp.lock.{}",
                abs_path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "x".to_owned())
            ))
        };
        let lock_file = open_no_follow(&lock_path).map_err(|e| {
            // O_NOFOLLOW causes ELOOP when the final component is a symlink.
            #[cfg(unix)]
            {
                if e.raw_os_error() == Some(libc::ELOOP) {
                    return WriteError::PathDenied("lock marker is a symlink".into());
                }
            }
            // TOCTOU: parent directory may have been removed between the
            // exists() check above and the open() call.
            if e.kind() == std::io::ErrorKind::NotFound {
                return WriteError::NotFound(rel_str.clone());
            }
            WriteError::from(e)
        })?;
        // Acquiring a contended flock blocks the calling thread.  Run it on
        // the blocking thread pool so Tokio worker threads remain free.
        // The file is moved back out so it can later be moved into the
        // second spawn_blocking that releases the lock after the commit.
        let lock_file = tokio::task::spawn_blocking(move || {
            FileExt::lock_exclusive(&lock_file)?;
            Ok::<_, std::io::Error>(lock_file)
        })
        .await
        .map_err(|e| WriteError::Internal(format!("lock task panicked: {e}")))?
        .map_err(|e| WriteError::Internal(format!("could not acquire write lock: {e}")))?;

        // Step 3: read current content.
        let (current_content, current_sha): (Option<String>, Option<String>) = if is_create {
            if abs_path.exists() {
                return Err(WriteError::PathDenied(format!(
                    "{rel_str} already exists (Create mutation)"
                )));
            }
            (None, None)
        } else {
            match tokio::fs::read(&abs_path).await {
                Ok(bytes) => {
                    let s = String::from_utf8(bytes)
                        .map_err(|e| WriteError::Internal(format!("non-utf8 content: {e}")))?;
                    let sha = Repo::compute_blob_sha(s.as_bytes())?;
                    (Some(s), Some(sha))
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(WriteError::NotFound(rel_str.clone()));
                }
                Err(e) => return Err(e.into()),
            }
        };

        // Step 4: optimistic-concurrency check.
        if let (Some(expected), Some(actual)) =
            (req.expected_sha.as_deref(), current_sha.as_deref())
        {
            if expected != actual {
                return Err(WriteError::Conflict {
                    current_sha: actual.to_owned(),
                });
            }
        }

        // Step 5: apply mutation.
        let (new_content, is_delete) = match req.mutation {
            Mutation::ReplaceContent(s) => (Some(s), false),
            Mutation::Create(s) => (Some(s), false),
            Mutation::Apply(f) => {
                let current = current_content.as_deref().unwrap_or("");
                let next = f(current).map_err(|e| WriteError::Mutation(e.0))?;
                (Some(next), false)
            }
            Mutation::Delete => (None, true),
        };

        let old_for_diff = current_content.clone().unwrap_or_default();
        let new_for_diff = new_content.clone().unwrap_or_default();

        // Step 6: policy scan on changed lines.
        if let Some(ref nc) = new_content {
            let changed = diff::changed_line_nos(&old_for_diff, nc);
            // Skip the scan when no new lines are introduced (e.g. pure
            // deletions or a no-op): an empty `changed` would otherwise cause
            // scan_with_allowlist to scan the entire file, which can block
            // edits that only remove content (e.g. deleting a secret).
            if !changed.is_empty() {
                let hits =
                    policy::scan_with_allowlist(nc, &changed, &self.policy, &self.policy_allowlist);
                if let Some(blocking) = hits
                    .iter()
                    .find(|h| matches!(h.severity, Severity::Block))
                    .cloned()
                {
                    return Err(WriteError::PolicyViolation {
                        category: category_name(blocking.category).to_owned(),
                        line_no: blocking.line_no,
                        redacted_excerpt: blocking.redacted_excerpt,
                    });
                }
                for warn in hits.iter().filter(|h| matches!(h.severity, Severity::Warn)) {
                    tracing::warn!(
                        category = %category_name(warn.category),
                        line_no = warn.line_no,
                        path = %rel_str,
                        "policy warning"
                    );
                }
            }
        }

        // Step 7: compute diff.
        let diff_text = diff::unified(
            &old_for_diff,
            &new_for_diff,
            &rel_str,
            diff::DEFAULT_CONTEXT_LINES,
            diff::DEFAULT_MAX_LINES,
        );

        let new_blob_sha = if is_delete {
            String::from("0000000000000000000000000000000000000000")
        } else {
            Repo::compute_blob_sha(new_for_diff.as_bytes())?
        };

        // Step 8: dry-run short-circuit.
        if req.dry_run {
            return Ok(WriteOutcome {
                new_blob_sha,
                commit_sha: None,
                diff: diff_text,
                path: rel_str,
            });
        }

        // Short-circuit: no effective change; skip disk write and git commit.
        if !is_delete && old_for_diff == new_for_diff {
            return Ok(WriteOutcome {
                new_blob_sha,
                commit_sha: None,
                diff: diff_text,
                path: rel_str,
            });
        }

        // Pre-compute the commit message before entering spawn_blocking — req
        // borrows from the caller and cannot be sent across thread boundaries.
        // Collapse control chars here (pure string work, not blocking I/O).
        let collapse = |s: &str| -> String {
            s.chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect()
        };
        let safe_summary = collapse(&req.summary);
        let message = format!(
            "mcp: {tool} {summary}\n\n{path}\n\ntoken={tid}\n",
            tool = req.tool_name,
            summary = safe_summary.trim(),
            path = collapse(&rel_str),
            tid = collapse(&req.identity.token_id),
        );

        // Steps 9+10 are blocking (filesystem writes and git commit with
        // thread-sleep retry backoff). Run them on the blocking thread pool so
        // they cannot stall Tokio worker threads under contention.
        // lock_file is moved in and returned on success so the flock remains
        // held through step 11 (index update) in the async frame, giving the
        // full lock-held-through-step-11 guarantee. On error the LockGuard
        // releases the flock inside the blocking task.
        let had_current = current_content.is_some();
        let repo = Arc::clone(&self.repo);
        let author_name = self.author_name.clone();
        let author_email = self.author_email.clone();
        let rel_str_for_commit = rel_str.clone();
        let abs_path_for_index = abs_path.clone();

        let (commit_oid, lock_file) = tokio::task::spawn_blocking(
            move || -> Result<(git2::Oid, std::fs::File), WriteError> {
                // RAII guard: release the flock on the error path.  On success the
                // file is taken out of the guard and returned to the async frame so
                // the lock remains held through step 11.  The marker file is
                // intentionally left in place; see the comment near lock_exclusive.
                struct LockGuard(Option<std::fs::File>);
                impl LockGuard {
                    fn into_inner(mut self) -> std::fs::File {
                        self.0.take().expect("already consumed")
                    }
                }
                impl Drop for LockGuard {
                    fn drop(&mut self) {
                        if let Some(ref f) = self.0 {
                            let _ = FileExt::unlock(f);
                        }
                    }
                }
                let flock = LockGuard(Some(lock_file));

                // Capture permissions before step 9 so the rollback can restore them.
                // For Delete the file disappears in step 9, so we must read them now.
                // For Replace/Apply the main write preserves them (set_permissions),
                // but rollback creates a fresh inode via write_no_follow, which would
                // reset mode bits unless we explicitly re-apply them.
                let pre_step9_perms: Option<std::fs::Permissions> = if is_delete || had_current {
                    std::fs::metadata(&abs_path).ok().map(|m| m.permissions())
                } else {
                    None
                };

                // Step 9: atomic write (or delete).
                if is_delete {
                    std::fs::remove_file(&abs_path).map_err(|e| match e.kind() {
                        std::io::ErrorKind::NotFound => {
                            WriteError::NotFound(rel_str_for_commit.clone())
                        }
                        _ => WriteError::Internal(e.to_string()),
                    })?;
                    if let Some(parent) = abs_path.parent() {
                        if let Ok(dir) = std::fs::File::open(parent) {
                            let _ = dir.sync_all();
                        }
                    }
                } else {
                    // Use a collision-resistant suffix: monotonic process counter +
                    // PID so concurrent threads and concurrent processes never collide.
                    // create_no_follow additionally opens with O_NOFOLLOW + O_EXCL, so
                    // even a lucky guess of the name cannot redirect the write.
                    static SEQ: AtomicU64 = AtomicU64::new(0);
                    let pid = std::process::id();
                    let stem = abs_path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| "f".to_owned());
                    let parent_dir = abs_path.parent().unwrap_or(abs_path.as_path());
                    // Retry on AlreadyExists: a stale tmp file from a crashed process
                    // with the same (reused) PID won't block writes indefinitely.
                    let tmp_path = loop {
                        let uid = SEQ.fetch_add(1, Ordering::Relaxed);
                        let path = parent_dir.join(format!(".kbmcp.tmp.{stem}.{pid}.{uid}"));
                        match create_no_follow(&path) {
                            Ok(mut tmp) => {
                                use std::io::Write;
                                let res = tmp
                                    .write_all(new_for_diff.as_bytes())
                                    .and_then(|_| tmp.sync_all());
                                if let Err(e) = res {
                                    let _ = std::fs::remove_file(&path);
                                    return Err(WriteError::from(e));
                                }
                                break path;
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                            Err(e) => return Err(WriteError::from(e)),
                        }
                    };
                    // Preserve mode bits from the pre-existing file on updates so that
                    // a rename onto a new inode doesn't silently reset custom permissions.
                    if had_current {
                        if let Ok(meta) = std::fs::metadata(&abs_path) {
                            let _ = std::fs::set_permissions(&tmp_path, meta.permissions());
                        }
                    }
                    if let Err(e) = std::fs::rename(&tmp_path, &abs_path) {
                        let _ = std::fs::remove_file(&tmp_path);
                        return Err(WriteError::Internal(format!("atomic rename failed: {e}")));
                    }
                    if let Some(parent) = abs_path.parent() {
                        if let Ok(dir) = std::fs::File::open(parent) {
                            let _ = dir.sync_all();
                        }
                    }
                }

                // Step 10: stage + commit.
                let commit_result = {
                    let repo = repo
                        .lock()
                        .map_err(|_| WriteError::Internal("repo mutex poisoned".into()))?;
                    let sig = Signature::now(&author_name, &author_email)
                        .map_err(|e| WriteError::Internal(format!("signature: {e}")))?;
                    repo.commit_change(Path::new(&rel_str_for_commit), &message, &sig)
                        .map_err(WriteError::from)
                };
                match commit_result {
                    Ok(oid) => Ok((oid, flock.into_inner())),
                    Err(e) => {
                        // Rollback step 9: restore disk to its pre-write state so the
                        // caller doesn't observe a filesystem change without a commit.
                        if is_delete || had_current {
                            // Use temp+rename (not std::fs::write) so the rollback
                            // cannot follow a symlink that replaced abs_path between
                            // the earlier O_NOFOLLOW checks and this point.
                            let _ = write_no_follow(
                                &abs_path,
                                old_for_diff.as_bytes(),
                                pre_step9_perms,
                            );
                        } else {
                            // Create mutation: file did not exist before, remove it.
                            let _ = std::fs::remove_file(&abs_path);
                        }
                        Err(e)
                    }
                }
            },
        )
        .await
        .map_err(|e| WriteError::Internal(format!("blocking task panicked: {e}")))??;

        // Step 11: index update (best-effort; watcher reconciles on failure).
        // The flock (lock_file) is still held here — released after the update.
        if is_delete {
            if let Err(e) = self.index.delete_entity(&rel_str).await {
                tracing::warn!(path = %rel_str, error = %e, "index delete failed; watcher will reconcile");
            }
        } else {
            match parse_file(&self.root, &abs_path_for_index, Path::new(&rel_str)) {
                Ok((entity, tasks)) => {
                    if let Err(e) = self.index.upsert_entity(&entity, &tasks).await {
                        tracing::warn!(path = %rel_str, error = %e, "index upsert failed; watcher will reconcile");
                    }
                }
                Err(e) => {
                    tracing::warn!(path = %rel_str, error = %e, "post-commit parse failed; watcher will reconcile");
                }
            }
        }

        // Release the flock now that step 11 is complete.
        let _ = FileExt::unlock(&lock_file);
        drop(lock_file);

        Ok(WriteOutcome {
            new_blob_sha,
            commit_sha: Some(commit_oid.to_string()),
            diff: diff_text,
            path: rel_str,
        })
    }
}

/// Open (or create) `path` without following a symlink in the final component.
/// On Unix targets this sets `O_NOFOLLOW`; `ELOOP` (`FilesystemLoop`) is
/// returned if the path is a symlink. On non-Unix platforms the flag is a no-op.
fn open_no_follow(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).truncate(false).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path)
}

/// Create a new file at `path` without following a symlink in the final component.
/// On Unix targets, fails if the path already exists (`O_EXCL`) or is a symlink (`O_NOFOLLOW`).
/// On non-Unix platforms `O_NOFOLLOW` is a no-op; `O_EXCL` still applies.
fn create_no_follow(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path)
}

/// Write `content` to `path` atomically via a temp-file + rename, without
/// following a symlink in the final path component. If `path` has been replaced
/// by a symlink after earlier O_NOFOLLOW checks, rename(2) replaces the symlink
/// directory-entry rather than writing through it, preserving the KB-root
/// confinement guarantee.
///
/// `perms`, when provided, are applied to the temp file before the rename so
/// that the resulting inode inherits the caller's desired mode bits rather than
/// the process umask.
fn write_no_follow(
    path: &Path,
    content: &[u8],
    perms: Option<std::fs::Permissions>,
) -> std::io::Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let stem = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "f".to_owned());
    let parent_dir = path.parent().unwrap_or(path);
    let pid = std::process::id();
    loop {
        let uid = SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = parent_dir.join(format!(".kbmcp.tmp.{stem}.{pid}.{uid}"));
        match create_no_follow(&tmp_path) {
            Ok(mut tmp) => {
                use std::io::Write;
                let res = tmp.write_all(content).and_then(|_| tmp.sync_all());
                if let Err(e) = res {
                    let _ = std::fs::remove_file(&tmp_path);
                    return Err(e);
                }
                if let Some(ref p) = perms {
                    let _ = std::fs::set_permissions(&tmp_path, p.clone());
                }
                drop(tmp);
                let rename_result = std::fs::rename(&tmp_path, path).inspect_err(|_| {
                    let _ = std::fs::remove_file(&tmp_path);
                });
                if rename_result.is_ok() {
                    if let Some(parent) = path.parent() {
                        if let Ok(dir) = std::fs::File::open(parent) {
                            let _ = dir.sync_all();
                        }
                    }
                }
                return rename_result;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

fn category_name(c: Category) -> &'static str {
    c.as_str()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deny_prefix_matches_subpath() {
        assert!(WritePipeline::path_denied(Path::new("templates/foo.md")).is_some());
        assert!(WritePipeline::path_denied(Path::new("archive/2024/x.md")).is_some());
        assert!(WritePipeline::path_denied(Path::new("projects/foo.md")).is_none());
    }

    #[test]
    fn dot_component_normalization_blocks_deny_bypass() {
        // execute_inner strips CurDir components before calling path_denied so
        // that `./templates/x.md` cannot bypass the deny list.
        let raw = PathBuf::from("./templates/x.md");
        let normalized: PathBuf = raw
            .components()
            .filter(|c| !matches!(c, std::path::Component::CurDir))
            .collect();
        assert_eq!(normalized, PathBuf::from("templates/x.md"));
        assert!(WritePipeline::path_denied(&normalized).is_some());
    }
}
