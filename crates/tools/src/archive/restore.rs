//! `archive_restore` — inverse of `archive_move`. Recreates the entity at its
//! original path from `archive/<path>`, then deletes the archived copy.
//! Admin-scoped. Recreates the original first so a mid-flow failure leaves the
//! archived copy intact.

use std::path::PathBuf;

use kbmcp_storage::write::{Mutation, WriteError, WriteRequest};
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use crate::error;
use crate::write::{WriteCtx, WriteResult, map_write_error};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Original (non-archive) path to restore to (e.g. `projects/foo.md`). A
    /// leading `archive/` is stripped for convenience.
    pub path: String,
    #[serde(default)]
    pub dry_run: bool,
}

pub async fn run(
    ctx: &WriteCtx,
    identity: kbmcp_auth::TokenIdentity,
    args: Args,
) -> Result<CallToolResult, ErrorData> {
    let mut path = args.path.trim().trim_matches('/').to_owned();
    if let Some(stripped) = path.strip_prefix("archive/") {
        path = stripped.to_owned();
    }
    if path.is_empty() {
        return Err(error::invalid_args("path", "must not be empty"));
    }
    let archive_path = format!("archive/{path}");

    // Read the archived copy.
    let abs = ctx.root.path().join(&archive_path);
    let content = tokio::fs::read_to_string(&abs).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            map_write_error(WriteError::NotFound(archive_path.clone()))
        } else {
            error::internal(e)
        }
    })?;

    if !args.dry_run {
        if let Some(parent) = ctx.root.path().join(&path).parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(error::internal)?;
        }
    }

    // Step 1: recreate the original.
    let create_req = WriteRequest {
        path: PathBuf::from(&path),
        mutation: Mutation::Create(content),
        expected_sha: None,
        dry_run: args.dry_run,
        tool_name: "archive_restore",
        summary: format!("restore {path} from archive"),
        identity: identity.clone(),
    };
    let create_outcome = ctx
        .pipeline
        .execute(create_req)
        .await
        .map_err(map_write_error)?;

    // Step 2: delete the archived copy.
    let delete_req = WriteRequest {
        path: PathBuf::from(&archive_path),
        mutation: Mutation::Delete,
        expected_sha: None,
        dry_run: args.dry_run,
        tool_name: "archive_restore",
        summary: format!("remove archived copy {archive_path}"),
        identity,
    };
    let _delete_outcome = ctx
        .pipeline
        .execute_archive_delete(delete_req)
        .await
        .map_err(map_write_error)?;

    let mut result = WriteResult::from_outcome(&create_outcome, args.dry_run);
    result.entity = Some(json!({
        "restored_path": path,
        "former_archive_path": archive_path,
    }));
    let value = serde_json::to_value(&result).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}
