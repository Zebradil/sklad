//! `tasks_move` — relocate a task line from one parent entity's `## Tasks`
//! section to another's. Two commits: remove from source (under
//! `expected_sha` optimistic concurrency), then insert into the destination.

use std::path::PathBuf;

use kbmcp_domain::tasks::parse_line;
use kbmcp_storage::write::{Mutation, MutationError, WriteRequest};
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::error;
use crate::tasks::create::{ParentRef, resolve_parent, task_view_json};
use crate::write::task_edit::{
    TaskPatch, find_line_by_marker, insert_under_tasks_heading, remove_line, rewrite_line,
};
use crate::write::{WriteCtx, WriteResult, map_write_error};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    pub id_marker: String,
    /// Destination parent entity (project / area / journal page).
    pub to: ParentRef,
    /// Optimistic-concurrency guard on the **source** file. Obtain it from a
    /// prior `kb_get` of the source entity.
    pub expected_sha: String,
    /// Optional source path hint. If omitted, the index is scanned.
    #[serde(default)]
    pub from_path: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
}

pub async fn run(
    ctx: &WriteCtx,
    identity: kbmcp_auth::TokenIdentity,
    args: Args,
) -> Result<CallToolResult, ErrorData> {
    let marker = args.id_marker.trim().to_owned();
    if marker.is_empty() {
        return Err(error::invalid_args("id_marker", "must not be empty"));
    }

    let source_path = match args.from_path.as_deref() {
        Some(p) => p.to_owned(),
        None => crate::tasks::update::find_task_parent_path(ctx, &marker).await?,
    };
    let dest_path = resolve_parent(ctx, &args.to).await?;

    if source_path == dest_path {
        return Err(error::invalid_args(
            "to",
            "source and destination are the same entity",
        ));
    }

    // Locate the task in the source and build the clean line we will reinsert.
    let source_abs = ctx.root.path().join(&source_path);
    let source_content = tokio::fs::read_to_string(&source_abs).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            error::invalid_args("from_path", "source file not found")
        } else {
            error::internal(e)
        }
    })?;
    let (_, parsed) = find_line_by_marker(&source_content, &marker).ok_or_else(|| {
        error::invalid_args("id_marker", "no task with this marker in the source file")
    })?;
    let clean_line = rewrite_line(&parsed, &TaskPatch::default());

    // Pre-check the destination exists so a successful source removal is not
    // followed by a "destination missing" failure (which would lose the task).
    let dest_abs = ctx.root.path().join(&dest_path);
    if !tokio::fs::try_exists(&dest_abs).await.unwrap_or(false) {
        return Err(error::invalid_args(
            "to",
            "destination entity file does not exist",
        ));
    }

    // Step 1: remove the line from the source (optimistic concurrency).
    let marker_for_remove = marker.clone();
    let remove_mutation = Mutation::Apply(Box::new(move |content: &str| {
        let (line_no, _) = find_line_by_marker(content, &marker_for_remove).ok_or_else(|| {
            MutationError(format!("task with id_marker {marker_for_remove} not found"))
        })?;
        Ok(remove_line(content, line_no))
    }));
    let remove_req = WriteRequest {
        path: PathBuf::from(&source_path),
        mutation: remove_mutation,
        expected_sha: Some(args.expected_sha.clone()),
        dry_run: args.dry_run,
        tool_name: "tasks_move",
        summary: format!("move task {marker} out of {source_path}"),
        identity: identity.clone(),
    };
    let _remove_outcome = ctx
        .pipeline
        .execute(remove_req)
        .await
        .map_err(map_write_error)?;

    // Step 2: insert the line into the destination under `## Tasks`.
    let line_for_insert = clean_line.clone();
    let insert_mutation = Mutation::Apply(Box::new(move |content: &str| {
        Ok(insert_under_tasks_heading(content, &line_for_insert))
    }));
    let insert_req = WriteRequest {
        path: PathBuf::from(&dest_path),
        mutation: insert_mutation,
        expected_sha: None,
        dry_run: args.dry_run,
        tool_name: "tasks_move",
        summary: format!("move task {marker} into {dest_path}"),
        identity,
    };
    let insert_outcome = ctx
        .pipeline
        .execute(insert_req)
        .await
        .map_err(map_write_error)?;

    let mut result = WriteResult::from_outcome(&insert_outcome, args.dry_run);
    result.id_marker = Some(marker.clone());

    // Project the task at its new location.
    if !args.dry_run {
        if let Ok(content) = tokio::fs::read_to_string(&dest_abs).await {
            for (i, line) in content.lines().enumerate() {
                if let Some(pl) = parse_line(line) {
                    if pl.id_marker.as_deref() == Some(marker.as_str()) {
                        result.task = Some(task_view_json(&pl, &dest_path, (i + 1) as i64));
                        break;
                    }
                }
            }
        }
    } else {
        result.task = Some(task_view_json(&parsed, &dest_path, 0));
    }

    let value = serde_json::to_value(&result).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}
