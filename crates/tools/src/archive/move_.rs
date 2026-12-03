//! `archive_move` — relocate an entity under the archive prefix. Destructive, so
//! it requires `confirm: true` (admin-scoped). Copies the file under
//! the archive first, then deletes the original (two commits) so a mid-flow
//! failure leaves the archived copy rather than losing the file.

use std::path::PathBuf;

use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use rmcp::model::ErrorCode;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use sklad_storage::write::{Mutation, WriteError, WriteRequest};

use crate::error;
use crate::write::{WriteCtx, WriteResult, map_write_error};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Path of the entity to archive (e.g. `projects/foo.md`).
    pub path: String,
    /// Optimistic-concurrency guard on the source file. Recommended.
    #[serde(default)]
    pub expected_sha: Option<String>,
    #[serde(default)]
    pub confirm: bool,
    #[serde(default)]
    pub dry_run: bool,
}

pub async fn run(
    ctx: &WriteCtx,
    identity: sklad_auth::TokenIdentity,
    args: Args,
) -> Result<CallToolResult, ErrorData> {
    let path = args.path.trim().trim_matches('/').to_owned();
    if path.is_empty() {
        return Err(error::invalid_args("path", "must not be empty"));
    }
    let prefix = ctx
        .kb
        .snapshot()
        .settings
        .archive
        .clone()
        .ok_or_else(|| error::invalid_args("path", "the definition has no [archive] prefix"))?;
    if path == prefix || path.starts_with(&format!("{prefix}/")) {
        return Err(error::invalid_args(
            "path",
            "path is already archived; use archive_restore to bring it back",
        ));
    }
    let archive_path = format!("{prefix}/{path}");

    if !args.confirm {
        return Err(ErrorData::new(
            ErrorCode(-32005),
            "confirm_required: moving a file to the archive is destructive. Pass confirm=true."
                .to_owned(),
            Some(json!({
                "reason": "confirm_required",
                "hint": format!("Pass confirm: true to move {path} to {archive_path}"),
            })),
        ));
    }

    // Read the source so we can recreate it in the archive.
    let path = crate::kb::walked(&ctx.kb.snapshot(), &path)?;
    let abs = ctx.root.path().join(&path);
    let content = tokio::fs::read_to_string(&abs).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            map_write_error(WriteError::NotFound(path.clone()))
        } else {
            error::internal(e)
        }
    })?;

    // Step 1: copy into the archive.
    let create_req = WriteRequest {
        path: PathBuf::from(&archive_path),
        mutation: Mutation::Create(content),
        expected_sha: None,
        dry_run: args.dry_run,
        tool_name: "archive_move",
        summary: format!("archive {path}"),
        identity: identity.clone(),
    };
    let archive_outcome = ctx
        .pipeline
        .execute_archive_create(create_req)
        .await
        .map_err(map_write_error)?;

    // Step 2: delete the original.
    let delete_req = WriteRequest {
        path: PathBuf::from(&path),
        mutation: Mutation::Delete,
        expected_sha: args.expected_sha.clone(),
        dry_run: args.dry_run,
        tool_name: "archive_move",
        summary: format!("remove archived source {path}"),
        identity,
    };
    let _delete_outcome = ctx
        .pipeline
        .execute(delete_req)
        .await
        .map_err(map_write_error)?;

    let mut result = WriteResult::from_outcome(&archive_outcome, args.dry_run);
    result.entity = Some(json!({
        "archived_path": archive_path,
        "former_path": path,
    }));
    let value = serde_json::to_value(&result).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}
