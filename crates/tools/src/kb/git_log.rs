//! `kb_git_log` — recent commit history of the KB repo, optionally filtered to
//! a single path. Read-only; opens a fresh read-only git handle (revwalk does
//! not need the write pipeline's index lock).

use std::path::PathBuf;
use std::sync::Arc;

use kbmcp_storage::fs::Root;
use kbmcp_storage::git::Repo;
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error;

const DEFAULT_LIMIT: u32 = 20;
const MAX_LIMIT: u32 = 200;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    #[serde(default)]
    pub limit: Option<u32>,
    /// Restrict the log to commits that touched this path (e.g.
    /// `projects/foo.md`). Omit for the whole repo.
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
}

pub async fn run(root: &Arc<Root>, args: Args) -> Result<CallToolResult, ErrorData> {
    let limit = args.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as usize;
    let path_filter: Option<PathBuf> = match args.path.as_deref().map(str::trim) {
        Some(p) if !p.is_empty() => Some(PathBuf::from(p)),
        _ => None,
    };

    let root_path = root.path().to_path_buf();
    let commits = tokio::task::spawn_blocking(move || {
        let repo = Repo::open(&root_path)?;
        repo.log(limit, path_filter.as_deref())
    })
    .await
    .map_err(error::internal)?
    .map_err(error::internal)?;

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

    let value = serde_json::to_value(&GitLogResult { commits }).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}
