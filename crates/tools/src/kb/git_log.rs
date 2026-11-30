//! `kb_git_log` — recent commit history of the KB repo, optionally filtered to
//! a single path. Read-only; opens a fresh read-only git handle (revwalk does
//! not need the write pipeline's index lock).

use std::path::PathBuf;
use std::sync::Arc;

use kbmcp_storage::fs::Root;
use kbmcp_storage::git::Repo;
use kbmcp_storage::kb::Kb;
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error;

const DEFAULT_LIMIT: u32 = 20;
const MAX_LIMIT: u32 = 200;
/// Commits looked at per call, visible or not.
const MAX_EXAMINED: usize = 2000;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    #[serde(default)]
    pub limit: Option<u32>,
    /// Restrict the log to commits that touched this file or directory
    /// (e.g. `projects/foo.md`); it must exist in the KB. Omit for the whole
    /// repo.
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CommitView {
    pub sha: String,
    pub short_sha: String,
    pub author: String,
    pub email: String,
    pub time: String,
    pub summary: String,
    pub message: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct GitLogResult {
    pub commits: Vec<CommitView>,
    /// The walk stopped after examining its cap of commits; older ones
    /// may match.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

pub async fn run(kb: &Kb, root: &Arc<Root>, args: Args) -> Result<CallToolResult, ErrorData> {
    let limit = args.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as usize;
    // Only paths the snapshot lists, so history never confirms an excluded
    // file. The history of a deleted file is out of reach as well.
    let path_filter: Option<PathBuf> = match args.path.as_deref().map(str::trim) {
        Some(p) if !p.is_empty() => {
            Some(PathBuf::from(crate::kb::walked_or_dir(&kb.snapshot(), p)?))
        }
        _ => None,
    };

    let root_path = root.path().to_path_buf();
    let snapshot = kb.snapshot();
    let commits = tokio::task::spawn_blocking(move || {
        let repo = Repo::open(&root_path)?;
        // Commits that only touched paths the walk skips stay out of every
        // log, so their messages never surface.
        repo.log(
            limit,
            path_filter.as_deref(),
            &|p| snapshot.is_excluded(p),
            MAX_EXAMINED,
        )
    })
    .await
    .map_err(error::internal)?
    .map_err(error::internal)?;

    let (commits, truncated) = commits;
    let commits: Vec<CommitView> = commits
        .into_iter()
        .map(|c| CommitView {
            sha: c.sha,
            short_sha: c.short_sha,
            author: c.author,
            email: c.email,
            time: c.time_iso,
            summary: c.summary,
            message: c.message,
        })
        .collect();

    let value =
        serde_json::to_value(&GitLogResult { commits, truncated }).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}
