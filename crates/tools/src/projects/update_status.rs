use std::path::PathBuf;

use kbmcp_domain::frontmatter;
use kbmcp_storage::write::{Mutation, MutationError, WriteError, WriteRequest};
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use rmcp::model::ErrorCode;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use crate::error;
use crate::write::{WriteCtx, WriteResult, map_write_error};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    pub slug: String,
    pub status: String,
    #[serde(default)]
    pub confirm: bool,
    pub expected_sha: String,
    #[serde(default)]
    pub dry_run: bool,
}

pub async fn run(
    ctx: &WriteCtx,
    identity: kbmcp_auth::TokenIdentity,
    args: Args,
) -> Result<CallToolResult, ErrorData> {
    let slug = args.slug.trim().to_owned();
    if slug.is_empty() {
        return Err(error::invalid_args("slug", "must not be empty"));
    }
    let normalized = args.status.trim().to_ascii_lowercase();
    if !matches!(normalized.as_str(), "active" | "paused" | "done") {
        return Err(error::invalid_args(
            "status",
            "must be one of: active|paused|done",
        ));
    }

    let (project_path, is_folder) = crate::write::entry_path(ctx.root.path(), "projects", &slug);
    let archive_path = format!("archive/projects/{slug}.md");

    if normalized == "done" && is_folder {
        return Err(crate::write::folder_archive_unsupported("projects", &slug));
    }

    if normalized == "done" && !args.confirm {
        return Err(ErrorData::new(
            ErrorCode(-32005),
            "confirm_required: archiving a project is destructive. Pass confirm=true to proceed."
                .to_owned(),
            Some(json!({
                "reason": "confirm_required",
                "hint": "Pass confirm: true to archive this project to archive/projects/<slug>.md",
            })),
        ));
    }

    // For the done path, pre-read and transform the content once so that
    // both step 1 and step 2 use the same in-memory result — avoids a racy
    // re-read between the two pipeline calls.
    let updated_content_for_archive = if normalized == "done" {
        let abs = ctx.root.path().join(&project_path);
        let original = tokio::fs::read_to_string(&abs).await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                map_write_error(WriteError::NotFound(project_path.clone()))
            } else {
                error::internal(e)
            }
        })?;
        Some(rewrite_status(&original, &normalized).map_err(error::internal)?)
    } else {
        None
    };

    // Step 1: update frontmatter status in place.
    let new_status = normalized.clone();
    let update_mutation = match updated_content_for_archive.clone() {
        Some(content) => Mutation::Apply(Box::new(move |_: &str| Ok(content))),
        None => Mutation::Apply(Box::new(move |content: &str| {
            rewrite_status(content, &new_status)
        })),
    };
    let req = WriteRequest {
        path: PathBuf::from(&project_path),
        mutation: update_mutation,
        expected_sha: Some(args.expected_sha.clone()),
        dry_run: args.dry_run,
        tool_name: "projects_update_status",
        summary: format!("update status to {normalized} for {slug}"),
        identity: identity.clone(),
    };
    let outcome = ctx.pipeline.execute(req).await.map_err(map_write_error)?;

    if normalized != "done" {
        let result = WriteResult::from_outcome(&outcome, args.dry_run);
        let value = serde_json::to_value(&result).map_err(error::internal)?;
        return Ok(CallToolResult::structured(value));
    }

    // Step 2: archive — Create archive/projects/<slug>.md from the just-updated
    // content, then Delete the original. Two pipeline calls = two commits; the
    // intent is captured in the commit messages.
    let updated_content = updated_content_for_archive.unwrap();

    // Ensure archive parent dir exists (skip for dry_run to avoid filesystem side-effects).
    if !args.dry_run
        && let Some(parent) = ctx.root.path().join(&archive_path).parent()
    {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(error::internal)?;
    }

    let create_req = WriteRequest {
        path: PathBuf::from(&archive_path),
        mutation: Mutation::Create(updated_content),
        expected_sha: None,
        dry_run: args.dry_run,
        tool_name: "projects_update_status",
        summary: format!("archive project {slug}"),
        identity: identity.clone(),
    };
    // `archive/**` is denied by the pipeline path policy. Use the lower-level
    // archive helper instead.
    let archive_outcome = ctx
        .pipeline
        .execute_archive_create(create_req)
        .await
        .map_err(map_write_error)?;

    // Use the blob SHA from step 1 so a concurrent write between step 1 and
    // step 3 causes a conflict instead of silently discarding the intervening edit.
    let delete_req = WriteRequest {
        path: PathBuf::from(&project_path),
        mutation: Mutation::Delete,
        expected_sha: Some(outcome.new_blob_sha.clone()),
        dry_run: args.dry_run,
        tool_name: "projects_update_status",
        summary: format!("remove archived project source {slug}"),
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
        "former_path": project_path,
        "status": "done",
    }));
    let value = serde_json::to_value(&result).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}

fn rewrite_status(content: &str, status: &str) -> Result<String, MutationError> {
    let (mut fm, body) = frontmatter::parse(content)
        .map_err(|e| MutationError(format!("frontmatter parse: {e}")))?;
    fm.status = Some(status.to_owned());
    let serialized = frontmatter::serialize(&fm)
        .map_err(|e| MutationError(format!("frontmatter serialize: {e}")))?;
    Ok(format!("{serialized}{body}"))
}
