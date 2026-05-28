use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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

/// Auto-push hook: shells out to `git push <remote> <branch>` after each
/// successful commit. Failures are logged at WARN, increment the
/// `kbmcp_git_auto_push_failures_total` counter, and naturally surface via
/// `kb.health.kb_repo_unpushed_commits` (which counts commits ahead of the
/// remote-tracking branch). The pipeline never retries inline.
#[derive(Debug, Clone)]
pub struct AutoPushConfig {
    pub remote: String,
    pub branch: String,
    /// Optional override for `GIT_SSH_COMMAND` (e.g. to point at the deploy
    /// SSH key under `/data/state/git-key`).
    pub git_ssh_command: Option<String>,
}

/// Hard ceiling on each `git` shell-out. Without this a hung SSH handshake
/// (network blip, missing host key, jammed agent) leaks a `git` child plus
/// a tokio blocking-pool slot per write.
const GIT_CMD_TIMEOUT: Duration = Duration::from_secs(30);

/// Outcome of [`WritePipeline::preflight_remote`]. The variants double as
/// metric label values so an operator can tell SSH key / host-trust
/// failures from transient unreachability without grepping logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreflightOutcome {
    Ok,
    /// `auto_push` not configured; nothing to check.
    NotConfigured,
    /// `git ls-remote` returned a non-zero exit code (auth/permission/DNS).
    NonZeroExit,
    /// The `git` child did not exit within `GIT_CMD_TIMEOUT` and was killed.
    Timeout,
    /// The `git` process could not be spawned (binary missing, FD exhaustion).
    SpawnFailed,
}

impl PreflightOutcome {
    pub fn as_label(self) -> &'static str {
        match self {
            PreflightOutcome::Ok => "ok",
            PreflightOutcome::NotConfigured => "not_configured",
            PreflightOutcome::NonZeroExit => "non_zero_exit",
            PreflightOutcome::Timeout => "timeout",
            PreflightOutcome::SpawnFailed => "spawn_failed",
        }
    }
    pub fn is_ok(self) -> bool {
        matches!(self, PreflightOutcome::Ok | PreflightOutcome::NotConfigured)
    }
}

#[derive(Clone)]
pub struct WritePipeline {
    root: Root,
    repo: Arc<Mutex<Repo>>,
    index: Index,
    policy: PolicyConfig,
    policy_allowlist: Arc<Vec<Regex>>,
    author_name: String,
    author_email: String,
    auto_push: Option<AutoPushConfig>,
    /// Serializes background `git push` shell-outs. Without this, two near-
    /// simultaneous writes spawn racing `git push` children against the
    /// same remote — the loser logs as failure and is hidden by the next
    /// `kb_repo_unpushed_commits` tick.
    push_lock: Arc<Mutex<()>>,
    /// "A write happened, please push." Set by every caller; cleared by the
    /// push task before each push attempt. The push task re-runs while the
    /// flag is set after a push completes, so a commit that lands during an
    /// in-flight push always gets a trailing push — without this an idle
    /// gap (no further writes) would leave the trailing commit unpushed
    /// until `kb_repo_unpushed_commits` surfaces it.
    push_dirty: Arc<AtomicBool>,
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
            auto_push: None,
            push_lock: Arc::new(Mutex::new(())),
            push_dirty: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Enable post-commit `git push`. Errors surface only as logs +
    /// `kb_repo_unpushed_commits`, never as a `WriteError`.
    pub fn with_auto_push(mut self, cfg: AutoPushConfig) -> Self {
        self.auto_push = Some(cfg);
        self
    }

    /// Verify the configured remote is reachable. Best-effort: invokes
    /// `git ls-remote --heads <remote>` and logs a warning on failure so the
    /// operator notices SSH key / host trust issues at startup rather than
    /// on the first write. The returned outcome carries a labelled reason
    /// so the caller can emit per-cause metrics.
    pub fn preflight_remote(&self) -> PreflightOutcome {
        let Some(cfg) = self.auto_push.as_ref() else {
            return PreflightOutcome::NotConfigured;
        };
        let mut cmd = std::process::Command::new("git");
        cmd.current_dir(self.root.path())
            .args(["ls-remote", "--heads", &cfg.remote])
            // Hard-disable terminal prompts. `Stdio::null()` already
            // closes stdin in `run_with_timeout`, but git also probes
            // `isatty(stderr)` to decide whether to prompt; setting
            // GIT_TERMINAL_PROMPT=0 makes the refusal explicit and
            // surfaces a fast error instead of waiting out the timeout.
            .env("GIT_TERMINAL_PROMPT", "0");
        if let Some(env) = cfg.git_ssh_command.as_deref() {
            cmd.env("GIT_SSH_COMMAND", env);
        }
        match run_with_timeout(cmd, GIT_CMD_TIMEOUT) {
            Ok(out) if out.status.success() => PreflightOutcome::Ok,
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                tracing::warn!(
                    remote = %cfg.remote,
                    code = ?out.status.code(),
                    stderr = %stderr,
                    "auto_push pre-flight: remote not reachable",
                );
                PreflightOutcome::NonZeroExit
            }
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                tracing::warn!(
                    remote = %cfg.remote,
                    error = %e,
                    "auto_push pre-flight timed out",
                );
                PreflightOutcome::Timeout
            }
            Err(e) => {
                tracing::warn!(
                    remote = %cfg.remote,
                    error = %e,
                    "auto_push pre-flight failed to spawn",
                );
                PreflightOutcome::SpawnFailed
            }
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

        // Step 12 (sub-plan 09): best-effort auto_push. Spawned blocking so
        // network latency doesn't stall the response. Errors are logged and
        // surface only via kb.health.kb_repo_unpushed_commits.
        //
        // The JoinHandle is intentionally dropped: shutdown does NOT wait
        // for in-flight pushes. SIGTERM mid-push will orphan the `git`
        // child (still bounded by `GIT_CMD_TIMEOUT`). Acceptable because the
        // commit is already durable on disk; the next boot re-pushes it via
        // `kb_repo_unpushed_commits`. Holding shutdown open per write would
        // fight `stop_grace_period` under the compose supervisor.
        if let Some(push_cfg) = self.auto_push.clone() {
            let root_path = self.root.path().to_path_buf();
            let push_lock = self.push_lock.clone();
            let push_dirty = self.push_dirty.clone();
            // Mark "a commit needs pushing" before attempting the lock. If
            // another push is in flight, it will observe `dirty == true`
            // after its own push completes and re-run — guaranteeing the
            // trailing commit always reaches the remote without waiting
            // for the next write.
            push_dirty.store(true, Ordering::Release);
            tokio::task::spawn_blocking(move || {
                // Coalesce concurrent pushes. When a push is already in
                // flight, `try_lock` returns `WouldBlock` — drop this
                // attempt; the in-flight push will see our `push_dirty`
                // flag and re-run.
                //
                // Poisoned mutex: a prior push panicked. Recover the
                // guard so the queue keeps draining; log + bump failure
                // counter so the prior panic doesn't stay hidden.
                let _guard = match push_lock.try_lock() {
                    Ok(g) => g,
                    Err(std::sync::TryLockError::WouldBlock) => {
                        tracing::debug!(
                            "auto_push: another push in flight; flagged for trailing re-run"
                        );
                        metrics::counter!("kbmcp_git_auto_push_coalesced_total").increment(1);
                        return;
                    }
                    Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                        tracing::warn!("auto_push lock poisoned by prior panic; recovering");
                        metrics::counter!(
                            "kbmcp_git_auto_push_failures_total",
                            "reason" => "lock_poisoned",
                        )
                        .increment(1);
                        poisoned.into_inner()
                    }
                };
                // Loop until no commit landed during our push. Bounded by
                // the rate of writes — under steady write load this would
                // spin, but the lock is held so callers fall back to the
                // "another push in flight" path and just set the flag.
                loop {
                    // Clear before the push: any concurrent write between
                    // here and the end of `run_git_push` re-sets the flag
                    // and forces another iteration. Ordering: AcqRel so
                    // the clear happens-before the swap below.
                    push_dirty.store(false, Ordering::Release);
                    // Catch panics from `run_git_push` so the JoinHandle
                    // drop does not silently swallow them. The
                    // spawn_blocking pool itself recovers, but without
                    // this hook the operator has no visibility into
                    // recurring panic loops.
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        run_git_push(&root_path, &push_cfg);
                    }));
                    if result.is_err() {
                        tracing::error!("auto_push task panicked");
                        metrics::counter!(
                            "kbmcp_git_auto_push_failures_total",
                            "reason" => "panic",
                        )
                        .increment(1);
                        // Don't loop on panic — the next write will
                        // re-trigger and the flag is still set.
                        break;
                    }
                    if !push_dirty.load(Ordering::Acquire) {
                        break;
                    }
                    metrics::counter!("kbmcp_git_auto_push_trailing_total").increment(1);
                }
            });
        }

        Ok(WriteOutcome {
            new_blob_sha,
            commit_sha: Some(commit_oid.to_string()),
            diff: diff_text,
            path: rel_str,
        })
    }
}

fn run_git_push(workdir: &Path, cfg: &AutoPushConfig) {
    let mut cmd = std::process::Command::new("git");
    cmd.current_dir(workdir)
        .args(["push", &cfg.remote, &cfg.branch])
        .env("GIT_TERMINAL_PROMPT", "0");
    if let Some(env) = cfg.git_ssh_command.as_deref() {
        cmd.env("GIT_SSH_COMMAND", env);
    }
    match run_with_timeout(cmd, GIT_CMD_TIMEOUT) {
        Ok(out) if out.status.success() => {
            tracing::debug!(remote = %cfg.remote, branch = %cfg.branch, "auto_push ok");
            // Success counter paired with `kbmcp_git_auto_push_failures_total`
            // so SLO math can compute a push success rate.
            metrics::counter!("kbmcp_git_auto_push_total").increment(1);
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            tracing::warn!(
                remote = %cfg.remote,
                branch = %cfg.branch,
                code = ?out.status.code(),
                stderr = %stderr,
                "auto_push failed (kb.health.kb_repo_unpushed_commits will reflect this)",
            );
            metrics::counter!("kbmcp_git_auto_push_failures_total", "reason" => "non_zero_exit")
                .increment(1);
        }
        Err(e) => {
            let reason = if e.kind() == std::io::ErrorKind::TimedOut {
                "timeout"
            } else {
                "spawn"
            };
            tracing::warn!(error = %e, reason, "auto_push failed");
            metrics::counter!("kbmcp_git_auto_push_failures_total", "reason" => reason)
                .increment(1);
        }
    }
}

/// Run `cmd` with a hard wall-clock timeout. On timeout the child is sent
/// `Child::kill()` and reaped, and `ErrorKind::TimedOut` is returned.
///
/// stdout and stderr are drained on dedicated threads. `wait_with_output`
/// alone would deadlock if the child writes more than a pipe buffer (~64
/// KB on Linux) to stderr before exiting — e.g. verbose SSH output during
/// a hung handshake. Synchronous; call from inside `spawn_blocking`.
fn run_with_timeout(
    mut cmd: std::process::Command,
    timeout: Duration,
) -> std::io::Result<std::process::Output> {
    use std::io::Read;
    use std::process::Stdio;

    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null())
        .spawn()?;

    let mut stdout_pipe = child.stdout.take().expect("stdout piped");
    let mut stderr_pipe = child.stderr.take().expect("stderr piped");

    let stdout_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut buf);
        buf
    });
    let stderr_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buf);
        buf
    });

    // try_wait + sleep poll. We considered a wait-thread + channel design
    // to park instead of poll, but that requires sharing the `Child` so
    // the timeout branch can call `kill()`, and `Child::wait` takes
    // `&mut self`. The 100 ms cadence costs at most one wake per push and
    // is dwarfed by the 30 s `GIT_CMD_TIMEOUT`, so the simpler shape wins.
    let start = Instant::now();
    let status = loop {
        match child.try_wait()? {
            Some(s) => break s,
            None => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    // Pipe-draining threads exit on EOF after kill().
                    let _ = stdout_thread.join();
                    let _ = stderr_thread.join();
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!("git command exceeded {}s timeout", timeout.as_secs()),
                    ));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    };

    let stdout = stdout_thread.join().unwrap_or_default();
    let stderr = stderr_thread.join().unwrap_or_default();
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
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
