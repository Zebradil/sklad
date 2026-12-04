use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::RwLock as AsyncRwLock;

use fs2::FileExt;
use git2::Signature;
use sklad_auth::TokenIdentity;
use sklad_framework::PolicySeverity;

use crate::diff;
use crate::fs::{PathError, Root};
use crate::git::{GitError, Repo};
use crate::kb::Kb;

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
        rule: String,
        line_no: usize,
        redacted_match: String,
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
    /// Whether the commit reached the remote: `None` when nothing was
    /// committed or auto-push is disabled.
    pub pushed: Option<bool>,
}

/// Subpaths under the root that the pipeline always refuses to mutate. The
/// templates directory and the archive prefix come from the definition.
pub const DENY_PREFIXES: &[&str] = &[".git", ".kb", ".obsidian", ".trash"];

/// Auto-push hook: shells out to `git push <remote> <branch>` after each
/// successful commit. Failures are logged at WARN, increment the
/// `sklad_git_auto_push_failures_total` counter, and naturally surface via
/// `kb_health.kb_repo_unpushed_commits` (which counts commits ahead of the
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

/// Conflict-resolution strategy for [`AutoPullConfig`]. Mirrors the server's
/// `config::PullStrategy`; kept local so the storage crate has no dependency
/// on the server config types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullStrategy {
    /// `merge --ff-only`: integrate only when local has not diverged.
    FfOnly,
    /// `rebase`: replay local unpushed commits atop the fetched remote tip.
    Rebase,
}

/// Periodically `fetch` + integrate the remote branch into the working copy.
/// Drives [`WritePipeline::pull_once`].
#[derive(Debug, Clone)]
pub struct AutoPullConfig {
    pub remote: String,
    pub branch: String,
    pub strategy: PullStrategy,
    /// Optional override for `GIT_SSH_COMMAND` (shared with auto-push).
    pub git_ssh_command: Option<String>,
}

/// Outcome of one [`WritePipeline::pull_once`] tick. Variants double as
/// metric label values so an operator can distinguish a healthy no-op from a
/// divergence or a transient network failure without grepping logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullOutcome {
    /// Auto-pull not configured; nothing attempted.
    NotConfigured,
    /// Fetched, but the local branch was already at the remote tip — HEAD did
    /// not move, no reindex needed.
    UpToDate,
    /// Fetched + integrated; HEAD moved. The caller has reindexed and (when
    /// auto-push is on) pushed the rebased commits.
    Updated,
    /// Local and remote diverged and the strategy could not integrate:
    /// `ff-only` saw a non-fast-forward, or a `rebase` hit a conflict and was
    /// aborted cleanly. The working tree is unchanged; manual intervention is
    /// needed. Surfaced via `kb_repo_behind_remote`.
    Diverged,
    /// `git fetch` returned a non-zero exit (auth/permission/DNS/offline).
    FetchFailed,
    /// A `git` child exceeded `GIT_CMD_TIMEOUT` and was killed.
    Timeout,
    /// A `git` process could not be spawned (binary missing, FD exhaustion).
    SpawnFailed,
    /// A `rebase` conflict was followed by a failed `rebase --abort`, leaving
    /// `.git/rebase-merge`/`rebase-apply` behind. Auto-pull halts and the repo
    /// is flagged unhealthy: the working tree may hold conflict markers, so it
    /// must NOT be reindexed until an operator resolves it.
    StuckState,
}

impl PullOutcome {
    pub fn as_label(self) -> &'static str {
        match self {
            PullOutcome::NotConfigured => "not_configured",
            PullOutcome::UpToDate => "up_to_date",
            PullOutcome::Updated => "updated",
            PullOutcome::Diverged => "diverged",
            PullOutcome::FetchFailed => "fetch_failed",
            PullOutcome::Timeout => "timeout",
            PullOutcome::SpawnFailed => "spawn_failed",
            PullOutcome::StuckState => "stuck_state",
        }
    }
}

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
    kb: Arc<Kb>,
    author_name: String,
    author_email: String,
    auto_push: Option<AutoPushConfig>,
    auto_pull: Option<AutoPullConfig>,
    /// Read/write gate separating worktree mutations from the auto-pull
    /// rebase. Writes take the **read** side around steps 9–11 (file
    /// rename + commit + index update); the pull task takes the **write**
    /// side around its fetch + rebase. Concurrent writes still proceed in
    /// parallel (shared read), but a pull waits for all in-flight writes to
    /// finish committing first — so `git rebase` always starts against a
    /// clean tree and never trips over a half-written file. tokio's RwLock
    /// is write-preferring, so a pending pull won't starve under write load.
    /// Always present; when auto-pull is disabled nobody takes the write
    /// side, so the read guard is uncontended (a cheap atomic).
    git_gate: Arc<AsyncRwLock<()>>,
    /// Serializes background `git push` shell-outs. Without this, two near-
    /// simultaneous writes spawn racing `git push` children against the
    /// same remote — the loser logs as failure and is hidden by the next
    /// `kb_repo_unpushed_commits` tick. The pull task also takes this lock
    /// around its post-rebase push so it can't race a write-triggered push.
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
        kb: Arc<Kb>,
        author_name: String,
        author_email: String,
    ) -> Self {
        Self {
            root,
            repo,
            kb,
            author_name,
            author_email,
            auto_push: None,
            auto_pull: None,
            git_gate: Arc::new(AsyncRwLock::new(())),
            push_lock: Arc::new(Mutex::new(())),
            push_dirty: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Enable post-commit `git push`. A failed push never becomes a
    /// `WriteError`: it surfaces as `WriteOutcome::pushed == Some(false)`,
    /// logs, and `kb_repo_unpushed_commits`.
    pub fn with_auto_push(mut self, cfg: AutoPushConfig) -> Self {
        self.auto_push = Some(cfg);
        self
    }

    /// Enable periodic `fetch` + integrate of the remote branch. Drives
    /// [`Self::pull_once`], which the server calls on an interval timer.
    pub fn with_auto_pull(mut self, cfg: AutoPullConfig) -> Self {
        self.auto_pull = Some(cfg);
        self
    }

    /// Best-effort background `git push` of `HEAD` to the configured remote.
    /// No-op when `auto_push` is disabled. Spawned blocking so network
    /// latency never stalls the caller; coalesces concurrent pushes via
    /// `push_lock` + `push_dirty` so a commit that lands mid-push still gets
    /// a trailing push. Errors surface only as logs +
    /// `kb_repo_unpushed_commits`, never to the caller.
    ///
    /// The JoinHandle is intentionally dropped: shutdown does NOT wait for
    /// in-flight pushes. SIGTERM mid-push orphans the `git` child (still
    /// bounded by `GIT_CMD_TIMEOUT`). Acceptable because the commit is
    /// already durable on disk; the next boot re-pushes it via
    /// `kb_repo_unpushed_commits`.
    fn spawn_push(&self) {
        let Some(push_cfg) = self.auto_push.clone() else {
            return;
        };
        let root_path = self.root.path().to_path_buf();
        let push_lock = self.push_lock.clone();
        let push_dirty = self.push_dirty.clone();
        // Mark "a commit needs pushing" before attempting the lock. If
        // another push is in flight, it will observe `dirty == true` after
        // its own push completes and re-run — guaranteeing the trailing
        // commit always reaches the remote without waiting for the next write.
        push_dirty.store(true, Ordering::Release);
        tokio::task::spawn_blocking(move || {
            // Coalesce concurrent pushes. When a push is already in flight,
            // `try_lock` returns `WouldBlock` — drop this attempt; the
            // in-flight push will see our `push_dirty` flag and re-run.
            //
            // Poisoned mutex: a prior push panicked. Recover the guard so the
            // queue keeps draining; log + bump failure counter so the prior
            // panic doesn't stay hidden.
            let _guard = match push_lock.try_lock() {
                Ok(g) => g,
                Err(std::sync::TryLockError::WouldBlock) => {
                    tracing::debug!(
                        "auto_push: another push in flight; flagged for trailing re-run"
                    );
                    metrics::counter!("sklad_git_auto_push_coalesced_total").increment(1);
                    return;
                }
                Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                    tracing::warn!("auto_push lock poisoned by prior panic; recovering");
                    metrics::counter!(
                        "sklad_git_auto_push_failures_total",
                        "reason" => "lock_poisoned",
                    )
                    .increment(1);
                    poisoned.into_inner()
                }
            };
            // Loop until no commit landed during our push. Bounded by the
            // rate of writes — under steady write load this would spin, but
            // the lock is held so callers fall back to the "another push in
            // flight" path and just set the flag.
            loop {
                // Clear before the push: any concurrent write between here
                // and the end of `run_git_push` re-sets the flag and forces
                // another iteration.
                push_dirty.store(false, Ordering::Release);
                // Catch panics from `run_git_push` so the JoinHandle drop
                // does not silently swallow them.
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = run_git_push(&root_path, &push_cfg);
                }));
                if result.is_err() {
                    tracing::error!("auto_push task panicked");
                    metrics::counter!(
                        "sklad_git_auto_push_failures_total",
                        "reason" => "panic",
                    )
                    .increment(1);
                    // Don't loop on panic — the next write will re-trigger
                    // and the flag is still set.
                    break;
                }
                if !push_dirty.load(Ordering::Acquire) {
                    break;
                }
                metrics::counter!("sklad_git_auto_push_trailing_total").increment(1);
            }
        });
    }

    /// Push `HEAD` and wait for the result. `None` when auto-push is disabled.
    ///
    /// Waits for `push_lock` instead of coalescing like [`Self::spawn_push`],
    /// and always pushes at least once, so the returned result covers every
    /// commit made before the call. Re-pushes while `push_dirty` is set, so a
    /// background push that bailed on the held lock is not lost.
    async fn push_now(&self) -> Option<bool> {
        let cfg = self.auto_push.clone()?;
        let root_path = self.root.path().to_path_buf();
        let push_lock = self.push_lock.clone();
        let push_dirty = self.push_dirty.clone();
        let result = tokio::task::spawn_blocking(move || {
            let _guard = push_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            loop {
                push_dirty.store(false, Ordering::Release);
                let ok = run_git_push(&root_path, &cfg);
                if !push_dirty.load(Ordering::Acquire) {
                    return ok;
                }
            }
        })
        .await;
        Some(result.unwrap_or_else(|e| {
            tracing::error!(error = %e, "auto_push task panicked");
            false
        }))
    }

    /// Run one auto-pull tick: `fetch` the remote branch, then integrate it
    /// with the configured strategy (`ff-only` or `rebase`). Returns the
    /// [`PullOutcome`]; the server's interval task logs it and emits metrics.
    ///
    /// Locking: takes the **exclusive** side of the git gate (so all in-flight
    /// writes finish committing first and none start during the rebase) and,
    /// inside the blocking section, the `push_lock` (so no push reads HEAD
    /// while it is being rewritten). On a successful HEAD move it runs a full
    /// reindex (still under the gate, so no write can race the reindexed tree)
    /// and, when auto-push is enabled, pushes the rebased commits.
    ///
    /// Never leaves conflict markers in the working tree: a `rebase` conflict
    /// is aborted before this returns, and if the abort itself fails the tick
    /// returns [`PullOutcome::StuckState`] **without** reindexing.
    pub async fn pull_once(&self) -> PullOutcome {
        let Some(cfg) = self.auto_pull.clone() else {
            return PullOutcome::NotConfigured;
        };

        // Exclusive gate: drains in-flight writes and blocks new ones for the
        // duration of fetch + rebase (+ reindex below). tokio's RwLock is
        // write-preferring, so this can't starve under steady write load.
        let _gate = self.git_gate.write().await;

        let root_path = self.root.path().to_path_buf();
        let repo = Arc::clone(&self.repo);
        let push_lock = self.push_lock.clone();
        let cfg_for_blocking = cfg.clone();
        let identity = (self.author_name.clone(), self.author_email.clone());

        let outcome = tokio::task::spawn_blocking(move || {
            run_git_pull(&root_path, &cfg_for_blocking, &identity, &repo, &push_lock)
        })
        .await
        .unwrap_or_else(|e| {
            tracing::error!(error = %e, "pull task panicked");
            PullOutcome::StuckState
        });

        // Reindex only when the integration actually moved HEAD. Held under
        // the gate so a write can't commit a change the reindex would miss.
        // StuckState is deliberately excluded: the tree may carry conflict
        // markers and must not reach the index.
        if outcome == PullOutcome::Updated {
            self.kb.rebuild_async().await;
            // Rebase rewrote local commits onto the remote tip, leaving this
            // replica ahead of the remote. Push them back (no-op when
            // auto-push is disabled).
            self.spawn_push();
        }

        outcome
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

    /// The definition's `[policy]` scan over the lines a write adds, on every
    /// path (`[policy] include` narrows only `sklad check`): a blocking hit
    /// refuses the write, a warning is logged. No added lines, no scan, so
    /// deleting a secret always works.
    fn policy_check(&self, rel: &str, content: &str, changed: &[usize]) -> Result<(), WriteError> {
        if changed.is_empty() {
            return Ok(());
        }
        let hits = self.kb.snapshot().framework.policy_scan_any(content);
        let added: Vec<_> = hits.iter().filter(|h| changed.contains(&h.line)).collect();
        if let Some(hit) = added.iter().find(|h| h.severity == PolicySeverity::Block) {
            return Err(WriteError::PolicyViolation {
                category: hit.category.as_str().to_owned(),
                rule: hit.rule.to_owned(),
                line_no: hit.line,
                redacted_match: hit.redacted.clone(),
                // The framework's scan redacts the match only.
                redacted_excerpt: hit.redacted.clone(),
            });
        }
        for hit in added {
            tracing::warn!(
                category = %hit.category.as_str(),
                line_no = hit.line,
                path = %rel,
                "policy warning"
            );
        }
        Ok(())
    }

    /// The archive prefix, without its trailing `/`.
    fn archive_dir(&self) -> Result<String, WriteError> {
        self.kb
            .snapshot()
            .settings
            .archive
            .clone()
            .ok_or_else(|| WriteError::PathDenied("the definition has no [archive] prefix".into()))
    }

    /// The denied prefix `rel` falls under; the archive counts unless
    /// `allow_archive`.
    fn path_denied_with(&self, rel: &Path, allow_archive: bool) -> Option<String> {
        let settings = self.kb.snapshot().settings.clone();
        let mut deny: Vec<String> = DENY_PREFIXES.iter().map(|d| (*d).to_owned()).collect();
        deny.push(settings.templates.trim_end_matches('/').to_owned());
        if !allow_archive {
            deny.extend(settings.archive);
        }
        denied_prefix(rel, &deny)
    }

    /// Execute the request. Returns either a successful outcome or a typed
    /// error. On success a git commit is created unless `dry_run` is set or
    /// the request is a no-op (content is already identical to the new value).
    /// Variant of [`Self::execute`] that allows writes under `archive/**`.
    /// Used by `archive_move`. All other deny prefixes (`templates/`,
    /// `.git/`, …) still apply.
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
        let archive = self.archive_dir()?;
        if !rel_str.starts_with(&format!("{archive}/")) {
            return Err(WriteError::PathDenied(format!(
                "execute_archive_create requires a path under {archive}/, got: {rel_str}"
            )));
        }
        if !matches!(&req.mutation, Mutation::Create(_)) {
            return Err(WriteError::PathDenied(format!(
                "execute_archive_create only permits Create mutations, got: {:?}",
                req.mutation
            )));
        }
        let res = self.execute_inner_with(req, true).await;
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

    /// Variant of [`Self::execute`] that allows deleting a file under
    /// `archive/**`. Used by `archive_restore` to remove the archived copy
    /// after recreating the original. Only `Delete` mutations are permitted;
    /// all other deny prefixes still apply.
    pub async fn execute_archive_delete(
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
        let archive = self.archive_dir()?;
        if !rel_str.starts_with(&format!("{archive}/")) {
            return Err(WriteError::PathDenied(format!(
                "execute_archive_delete requires a path under {archive}/, got: {rel_str}"
            )));
        }
        if !matches!(&req.mutation, Mutation::Delete) {
            return Err(WriteError::PathDenied(format!(
                "execute_archive_delete only permits Delete mutations, got: {:?}",
                req.mutation
            )));
        }
        let res = self.execute_inner_with(req, true).await;
        match &res {
            Ok(out) => {
                tracing::info!(
                    outcome = "ok",
                    path = %out.path,
                    tool = %tool_name,
                    commit_sha = out.commit_sha.as_deref().unwrap_or(""),
                    dry_run,
                    duration_ms = started.elapsed().as_millis() as u64,
                    "write pipeline ok (archive delete)"
                );
            }
            Err(e) => {
                tracing::warn!(
                    outcome = "error",
                    path = %rel_str,
                    tool = %tool_name,
                    dry_run,
                    duration_ms = started.elapsed().as_millis() as u64,
                    error = %e,
                    "write pipeline err (archive delete)"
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
        let res = self.execute_inner_with(req, false).await;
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
        allow_archive: bool,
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
        if let Some(deny) = self.path_denied_with(&normalized, allow_archive) {
            return Err(WriteError::PathDenied(format!(
                "writes to {deny}/** are not allowed"
            )));
        }
        // Answered like a missing file, so a caller cannot probe for one.
        if self.kb.snapshot().is_excluded(&rel_str) {
            return Err(WriteError::NotFound(rel_str));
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
            self.policy_check(&rel_str, &new_content, &changed)?;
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
                pushed: None,
            });
        }

        if is_create {
            create_parents(self.root.path(), &normalized).map_err(|e| match e {
                Some(io) => WriteError::Internal(format!("create parent directory: {io}")),
                None => WriteError::NotFound(rel_str.clone()),
            })?;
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
            if let Some(deny) = self.path_denied_with(&canonical_rel, allow_archive) {
                return Err(WriteError::PathDenied(format!(
                    "writes to {deny}/** are not allowed"
                )));
            }
            // A symlink, or a case variant on a case-insensitive file
            // system: disk mutations would target a different file than git
            // stages. Answered like a missing file, so it cannot probe an
            // excluded directory either.
            if canonical_rel != normalized {
                return Err(WriteError::NotFound(rel_str));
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
                ".sklad.lock.{}",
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
            && expected != actual
        {
            return Err(WriteError::Conflict {
                current_sha: actual.to_owned(),
            });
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
            self.policy_check(&rel_str, nc, &changed)?;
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
                pushed: None,
            });
        }

        // Short-circuit: no effective change; skip disk write and git commit.
        if !is_delete && old_for_diff == new_for_diff {
            return Ok(WriteOutcome {
                new_blob_sha,
                commit_sha: None,
                diff: diff_text,
                path: rel_str,
                pushed: None,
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
        let message = format!(
            "{subject}\n\n{path}\n\ntoken={tid}\n",
            subject = commit_subject(req.tool_name, &collapse(&req.summary)),
            path = collapse(&rel_str),
            tid = collapse(&req.identity.token_id),
        );

        // Hold the read side of the git gate across steps 9–11. This admits
        // concurrent writes (shared read) but blocks the auto-pull rebase
        // (exclusive write) until every in-flight write has finished its
        // commit, so `git rebase` never starts against a tree that has a
        // renamed-but-not-yet-committed file in it. Dropped after the index
        // update below, before the push. Uncontended (a cheap atomic) when
        // auto-pull is disabled.
        let gate = self.git_gate.read().await;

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
                    if let Some(parent) = abs_path.parent()
                        && let Ok(dir) = std::fs::File::open(parent)
                    {
                        let _ = dir.sync_all();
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
                        let path = parent_dir.join(format!(".sklad.tmp.{stem}.{pid}.{uid}"));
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
                    if had_current && let Ok(meta) = std::fs::metadata(&abs_path) {
                        let _ = std::fs::set_permissions(&tmp_path, meta.permissions());
                    }
                    if let Err(e) = std::fs::rename(&tmp_path, &abs_path) {
                        let _ = std::fs::remove_file(&tmp_path);
                        return Err(WriteError::Internal(format!("atomic rename failed: {e}")));
                    }
                    if let Some(parent) = abs_path.parent()
                        && let Ok(dir) = std::fs::File::open(parent)
                    {
                        let _ = dir.sync_all();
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

        // Step 11: rebuild the index, so the caller's next read sees the
        // write. The flock (lock_file) is still held here.
        self.kb.rebuild_async().await;

        // Release the flock now that step 11 is complete.
        let _ = FileExt::unlock(&lock_file);
        drop(lock_file);

        // Release the gate before pushing so a waiting pull is not held up
        // by network latency.
        drop(gate);

        // Step 12: auto_push, awaited so the caller learns whether the commit
        // reached the remote. A failure never fails the write: the commit is
        // durable locally and the next push retries it.
        let pushed = self.push_now().await;

        Ok(WriteOutcome {
            new_blob_sha,
            commit_sha: Some(commit_oid.to_string()),
            diff: diff_text,
            path: rel_str,
            pushed,
        })
    }
}

fn run_git_push(workdir: &Path, cfg: &AutoPushConfig) -> bool {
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
            // Success counter paired with `sklad_git_auto_push_failures_total`
            // so SLO math can compute a push success rate.
            metrics::counter!("sklad_git_auto_push_total").increment(1);
            true
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            tracing::warn!(
                remote = %cfg.remote,
                branch = %cfg.branch,
                code = ?out.status.code(),
                stderr = %stderr,
                "auto_push failed (kb_health.kb_repo_unpushed_commits will reflect this)",
            );
            metrics::counter!("sklad_git_auto_push_failures_total", "reason" => "non_zero_exit")
                .increment(1);
            false
        }
        Err(e) => {
            let reason = if e.kind() == std::io::ErrorKind::TimedOut {
                "timeout"
            } else {
                "spawn"
            };
            tracing::warn!(error = %e, reason, "auto_push failed");
            metrics::counter!("sklad_git_auto_push_failures_total", "reason" => reason)
                .increment(1);
            false
        }
    }
}

/// Result of one `git` shell-out used by the pull path.
enum GitRun {
    /// Exited 0.
    Ok,
    /// Exited non-zero; carries stderr for logging.
    NonZero(String),
    /// Did not exit within `GIT_CMD_TIMEOUT`.
    Timeout,
    /// Could not be spawned (binary missing, FD exhaustion).
    SpawnFailed,
}

/// Run `git <args>` in `workdir` with the shared 30s timeout and prompt
/// suppression. `ssh` overrides `GIT_SSH_COMMAND` when set.
fn run_git(workdir: &Path, ssh: Option<&str>, args: &[&str]) -> GitRun {
    let mut cmd = std::process::Command::new("git");
    cmd.current_dir(workdir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0");
    if let Some(env) = ssh {
        cmd.env("GIT_SSH_COMMAND", env);
    }
    match run_with_timeout(cmd, GIT_CMD_TIMEOUT) {
        Ok(out) if out.status.success() => GitRun::Ok,
        Ok(out) => GitRun::NonZero(String::from_utf8_lossy(&out.stderr).into_owned()),
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => GitRun::Timeout,
        Err(_) => GitRun::SpawnFailed,
    }
}

/// Synchronous body of one auto-pull tick. Runs on the blocking pool while
/// the caller holds the exclusive git gate. Serializes against pushes via
/// `push_lock`, fetches the remote branch, integrates per `cfg.strategy`, and
/// reports whether HEAD moved. Never leaves the working tree mid-rebase.
fn run_git_pull(
    workdir: &Path,
    cfg: &AutoPullConfig,
    (name, email): &(String, String),
    repo: &Arc<Mutex<Repo>>,
    push_lock: &Arc<Mutex<()>>,
) -> PullOutcome {
    let ssh = cfg.git_ssh_command.as_deref();

    // Serialize against in-flight pushes: a push reads HEAD, and we are about
    // to rewrite it. Wait rather than skip — pull is infrequent. A poisoned
    // lock means a prior push panicked; recover the guard so auto-pull isn't
    // wedged forever.
    let _push_guard = push_lock.lock().unwrap_or_else(|p| p.into_inner());

    // Snapshot HEAD and the git dir up front. A poisoned repo mutex is
    // recovered (git2's handle isn't left in a corrupt state by a panic).
    let (head_before, git_dir) = {
        let r = repo.lock().unwrap_or_else(|p| p.into_inner());
        (r.head_oid().ok().flatten(), r.git_dir().to_path_buf())
    };

    // Step 1: fetch. Updates remote-tracking refs + FETCH_HEAD only; does not
    // touch HEAD, the index, or the working tree.
    match run_git(workdir, ssh, &["fetch", &cfg.remote, &cfg.branch]) {
        GitRun::Ok => {}
        GitRun::NonZero(stderr) => {
            tracing::warn!(remote = %cfg.remote, branch = %cfg.branch, stderr = %stderr,
                "auto_pull: fetch failed");
            return PullOutcome::FetchFailed;
        }
        GitRun::Timeout => return PullOutcome::Timeout,
        GitRun::SpawnFailed => return PullOutcome::SpawnFailed,
    }

    // Step 2: integrate FETCH_HEAD.
    let integrate = match cfg.strategy {
        PullStrategy::FfOnly => run_git(workdir, ssh, &["merge", "--ff-only", "FETCH_HEAD"]),
        // autoStash=false: the gate already guarantees a clean tree, and
        // autostash would mask a real dirty-tree bug + risk a stash-pop
        // conflict. Plain (linear) rebase — this replica authors simple
        // commits, never merges. Replayed commits need a committer
        // identity; the container has no git config, so pass the pipeline's.
        PullStrategy::Rebase => run_git(
            workdir,
            ssh,
            &[
                "-c",
                &format!("user.name={name}"),
                "-c",
                &format!("user.email={email}"),
                "-c",
                "rebase.autoStash=false",
                "rebase",
                "FETCH_HEAD",
            ],
        ),
    };

    match integrate {
        GitRun::Ok => {
            let head_after = {
                let r = repo.lock().unwrap_or_else(|p| p.into_inner());
                r.head_oid().ok().flatten()
            };
            if head_after == head_before {
                PullOutcome::UpToDate
            } else {
                tracing::info!(
                    remote = %cfg.remote, branch = %cfg.branch,
                    before = ?head_before.map(|o| o.to_string()),
                    after = ?head_after.map(|o| o.to_string()),
                    "auto_pull: integrated remote changes",
                );
                PullOutcome::Updated
            }
        }
        GitRun::NonZero(stderr) => match cfg.strategy {
            PullStrategy::FfOnly => {
                tracing::warn!(remote = %cfg.remote, branch = %cfg.branch, stderr = %stderr,
                    "auto_pull: local diverged, ff-only refused (manual merge needed)");
                PullOutcome::Diverged
            }
            PullStrategy::Rebase => {
                // Conflict (or other rebase failure). Abort to restore the
                // pre-rebase tree, then verify no rebase state lingers — a
                // surviving rebase-merge/-apply dir means a conflict-marked
                // tree the indexer must never see.
                let abort = run_git(workdir, ssh, &["rebase", "--abort"]);
                let stuck =
                    git_dir.join("rebase-merge").exists() || git_dir.join("rebase-apply").exists();
                if !matches!(abort, GitRun::Ok) || stuck {
                    tracing::error!(remote = %cfg.remote, branch = %cfg.branch, stderr = %stderr,
                        "auto_pull: rebase failed AND abort failed; repo left mid-rebase. \
                         Auto-pull halted until an operator resolves it");
                    PullOutcome::StuckState
                } else {
                    tracing::warn!(remote = %cfg.remote, branch = %cfg.branch, stderr = %stderr,
                        "auto_pull: rebase failed, aborted cleanly (manual rebase needed)");
                    PullOutcome::Diverged
                }
            }
        },
        GitRun::Timeout => PullOutcome::Timeout,
        GitRun::SpawnFailed => PullOutcome::SpawnFailed,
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
        let tmp_path = parent_dir.join(format!(".sklad.tmp.{stem}.{pid}.{uid}"));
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
                if rename_result.is_ok()
                    && let Some(parent) = path.parent()
                    && let Ok(dir) = std::fs::File::open(parent)
                {
                    let _ = dir.sync_all();
                }
                return rename_result;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

fn denied_prefix(rel: &Path, deny: &[String]) -> Option<String> {
    let s = rel.to_string_lossy().replace('\\', "/");
    deny.iter()
        .find(|d| !d.is_empty() && (s == **d || s.starts_with(&format!("{d}/"))))
        .cloned()
}

/// Longest commit subject we write, in chars. Summaries can carry a whole
/// task body; the full text is already in the committed file.
const MAX_SUBJECT_CHARS: usize = 100;

/// Creates the missing parent directories of `rel` under `root` (canonical),
/// one level at a time. Every existing level must canonicalize to itself, so
/// no directory is created through a symlink or a case variant of another
/// name; `Err(None)` refuses the path, `Err(Some)` is an I/O failure.
fn create_parents(root: &Path, rel: &Path) -> Result<(), Option<std::io::Error>> {
    let mut dir = root.to_path_buf();
    let Some(parent) = rel.parent() else {
        return Ok(());
    };
    for c in parent.components() {
        let std::path::Component::Normal(name) = c else {
            return Err(None);
        };
        dir.push(name);
        match std::fs::create_dir(&dir) {
            // Present already, possibly created by a concurrent write: the
            // checks below decide.
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(Some(e)),
        }
        let meta = std::fs::symlink_metadata(&dir).map_err(Some)?;
        if !meta.is_dir() || dir.canonicalize().map_err(Some)? != dir {
            return Err(None);
        }
    }
    Ok(())
}

fn commit_subject(tool: &str, summary: &str) -> String {
    let subject = format!("mcp: {tool} {}", summary.trim());
    if subject.chars().count() <= MAX_SUBJECT_CHARS {
        return subject;
    }
    let cut: String = subject.chars().take(MAX_SUBJECT_CHARS - 1).collect();
    format!("{}…", cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_subject_is_capped() {
        assert_eq!(commit_subject("t", " short "), "mcp: t short");
        let long = commit_subject("kb_create", &format!("create note: {}", "ж".repeat(300)));
        assert_eq!(long.chars().count(), MAX_SUBJECT_CHARS);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn deny_prefix_matches_subpath() {
        let deny = ["tpl".to_owned(), "archive".to_owned()];
        assert!(denied_prefix(Path::new("tpl/foo.md"), &deny).is_some());
        assert!(denied_prefix(Path::new("archive/2024/x.md"), &deny).is_some());
        assert!(denied_prefix(Path::new("archived/x.md"), &deny).is_none());
        assert!(denied_prefix(Path::new("projects/foo.md"), &deny).is_none());
    }

    #[test]
    fn dot_component_normalization_blocks_deny_bypass() {
        // execute_inner strips CurDir components before checking the deny
        // list so that `./tpl/x.md` cannot bypass it.
        let raw = PathBuf::from("./tpl/x.md");
        let normalized: PathBuf = raw
            .components()
            .filter(|c| !matches!(c, std::path::Component::CurDir))
            .collect();
        assert_eq!(normalized, PathBuf::from("tpl/x.md"));
        assert!(denied_prefix(&normalized, &["tpl".to_owned()]).is_some());
    }
}
