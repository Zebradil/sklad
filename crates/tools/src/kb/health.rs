//! `kb_health` — admin-scoped server status tool. Mirrors `/readyz` + extra
//! introspection that an LLM can read (git head, unpushed commits, index
//! counts, watcher lag, last write).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use serde::Serialize;
use sklad_storage::kb::Kb;

use crate::error;

/// State shared with the server crate. The server crate constructs an
/// `Arc<HealthState>` at startup and threads it into the handler via
/// `SkladHandler::new_with_write`.
pub struct HealthState {
    pub version: String,
    pub start_time: Instant,
    pub kb_path: PathBuf,
    pub last_watcher_lag_ms: Arc<AtomicU64>,
    pub last_write: Mutex<Option<LastWrite>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LastWrite {
    pub ts_unix_ms: u64,
    pub tool: String,
    pub outcome: String,
}

impl HealthState {
    pub fn new(
        version: String,
        kb_path: PathBuf,
        last_watcher_lag_ms: Arc<AtomicU64>,
    ) -> Arc<Self> {
        Arc::new(Self {
            version,
            start_time: Instant::now(),
            kb_path,
            last_watcher_lag_ms,
            last_write: Mutex::new(None),
        })
    }

    pub fn record_write(&self, tool: &str, outcome: &str) {
        let ts_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        if let Ok(mut guard) = self.last_write.lock() {
            *guard = Some(LastWrite {
                ts_unix_ms,
                tool: tool.to_owned(),
                outcome: outcome.to_owned(),
            });
        }
    }
}

#[derive(Debug, Serialize)]
struct HealthReport {
    version: String,
    uptime_seconds: u64,
    kb_path: String,
    kb_repo_head: Option<String>,
    kb_repo_dirty: bool,
    kb_repo_unpushed_commits: u32,
    index_entities: i64,
    index_tasks: i64,
    watcher_lag_ms: u64,
    last_write_outcome: Option<LastWrite>,
}

pub async fn run(kb: &Arc<Kb>, health: &Arc<HealthState>) -> Result<CallToolResult, ErrorData> {
    let s = kb.snapshot();
    let entities = s.index.stats().docs as i64;
    let tasks = s
        .docs()
        .iter()
        .map(|d| s.framework.parse_tasks(d).len() as i64)
        .sum();

    let kb_path_buf = health.kb_path.clone();
    let (head, unpushed) = tokio::task::spawn_blocking(move || repo_status(&kb_path_buf))
        .await
        .unwrap_or((None, 0));

    let last_write = health.last_write.lock().ok().and_then(|g| g.clone());

    let report = HealthReport {
        version: health.version.clone(),
        uptime_seconds: health.start_time.elapsed().as_secs(),
        kb_path: health.kb_path.display().to_string(),
        kb_repo_head: head,
        kb_repo_dirty: unpushed > 0,
        kb_repo_unpushed_commits: unpushed,
        index_entities: entities,
        index_tasks: tasks,
        watcher_lag_ms: health.last_watcher_lag_ms.load(Ordering::Relaxed),
        last_write_outcome: last_write,
    };

    let value = serde_json::to_value(&report).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}

/// Returns `(head_sha, unpushed_commits)`. Counts commits reachable from HEAD
/// but not from its upstream tracking branch. If there is no upstream,
/// reports `0` — single-user KBs with no remote are not "dirty" by definition.
fn repo_status(kb_path: &std::path::Path) -> (Option<String>, u32) {
    let Ok(repo) = git2::Repository::open(kb_path) else {
        return (None, 0);
    };
    let head_sha = repo
        .head()
        .ok()
        .and_then(|h| h.target())
        .map(|oid| oid.to_string());

    let unpushed = match (repo.head(), head_sha.as_deref()) {
        (Ok(head), Some(_)) => {
            let head_name = head.shorthand().unwrap_or("HEAD").to_owned();
            let upstream_ref = format!("refs/remotes/origin/{head_name}");
            match repo.refname_to_id(&upstream_ref) {
                Ok(upstream_oid) => {
                    let head_oid = head.target().unwrap();
                    let mut walk = match repo.revwalk() {
                        Ok(w) => w,
                        Err(_) => return (head_sha, 0),
                    };
                    if walk.push(head_oid).is_err() {
                        return (head_sha, 0);
                    }
                    if walk.hide(upstream_oid).is_err() {
                        return (head_sha, 0);
                    }
                    walk.filter_map(Result::ok).count() as u32
                }
                Err(_) => 0,
            }
        }
        _ => 0,
    };

    (head_sha, unpushed)
}
