//! `kb_diff_preview` — preview the unified diff of a full-content write
//! without committing. Runs the write pipeline in `dry_run` mode (a `Create`
//! when the target is absent, otherwise a `ReplaceContent`), so the caller
//! gets the same diff + policy verdict a real write would produce.
//!
//! This is a focused subset of the design-doc's "dry-run any mutating tool":
//! it previews a whole-file replacement, which every mutating tool ultimately
//! produces. The per-tool `dry_run: true` flag covers structured previews.

use std::path::PathBuf;

use kbmcp_storage::write::{Mutation, WriteRequest};
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::error;
use crate::write::{WriteCtx, WriteResult, map_write_error};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Target file path (e.g. `projects/foo.md`).
    pub path: String,
    /// Proposed full file content.
    pub content: String,
}

pub async fn run(
    ctx: &WriteCtx,
    identity: kbmcp_auth::TokenIdentity,
    args: Args,
) -> Result<CallToolResult, ErrorData> {
    let path = args.path.trim().to_owned();
    if path.is_empty() {
        return Err(error::invalid_args("path", "must not be empty"));
    }

    let abs = ctx.root.path().join(&path);
    let exists = tokio::fs::try_exists(&abs).await.unwrap_or(false);

    let mutation = if exists {
        Mutation::ReplaceContent(args.content)
    } else {
        Mutation::Create(args.content)
    };

    let req = WriteRequest {
        path: PathBuf::from(&path),
        mutation,
        expected_sha: None,
        dry_run: true,
        tool_name: "kb_diff_preview",
        summary: format!("preview write to {path}"),
        identity,
    };
    let outcome = ctx.pipeline.execute(req).await.map_err(map_write_error)?;
    // dry_run is always true here.
    let result = WriteResult::from_outcome(&outcome, true);
    let value = serde_json::to_value(&result).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}
