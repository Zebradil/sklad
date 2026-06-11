use std::collections::HashMap;
use std::path::PathBuf;

use kbmcp_storage::write::{Mutation, WriteRequest};
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::date::validate_iso_date;
use crate::error;
use crate::journal::get_today::{journal_path_for, today_in_tz};
use crate::kb::get::row_to_view;
use crate::write::{WriteCtx, WriteResult, map_write_error};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
}

pub async fn run(
    ctx: &WriteCtx,
    identity: kbmcp_auth::TokenIdentity,
    args: Args,
) -> Result<CallToolResult, ErrorData> {
    let date = match args.date {
        Some(s) => {
            validate_iso_date(&s).map_err(|m| error::invalid_args("date", m))?;
            s
        }
        None => today_in_tz(&ctx.journal_tz),
    };
    let path = journal_path_for(&date);

    // If it already exists, return a WriteResult shell (no write) so the
    // response shape is always consistent with the create path.
    if let Some(row) = ctx.index.get_entity(&path).await.map_err(error::internal)? {
        let view = row_to_view(&row)?;
        let mut result =
            WriteResult::from_read(view.path.clone(), view.blob_sha.clone(), args.dry_run);
        result.entity = Some(serde_json::to_value(&view).map_err(error::internal)?);
        let value = serde_json::to_value(&result).map_err(error::internal)?;
        return Ok(CallToolResult::structured(value));
    }

    // Also check the filesystem in case the index is stale (e.g. file was
    // created out-of-band and the watcher hasn't caught up yet).
    let abs = ctx.root.path().join(&path);
    if abs.exists() {
        // Force-index the file so we can return a proper view.
        let rel = PathBuf::from(&path);
        if let Ok((entity, tasks)) = kbmcp_storage::parse_file(&ctx.root, &abs, &rel) {
            if let Err(e) = ctx.index.upsert_entity(&entity, &tasks).await {
                tracing::warn!(error = %e, path = %path, "failed to index journal file");
            }
            if let Ok(Some(row)) = ctx.index.get_entity(&path).await {
                let view = row_to_view(&row)?;
                let mut result =
                    WriteResult::from_read(view.path.clone(), view.blob_sha.clone(), args.dry_run);
                result.entity = Some(serde_json::to_value(&view).map_err(error::internal)?);
                let value = serde_json::to_value(&result).map_err(error::internal)?;
                return Ok(CallToolResult::structured(value));
            }
        }
        return Err(error::internal(
            "journal file exists but could not be indexed",
        ));
    }

    // Create from template.
    let body = render_daily_body(ctx, &date);

    // Ensure parent directories exist on disk before the pipeline tries to
    // resolve the write path (the pipeline canonicalizes the parent, which
    // requires it to exist). Skip for dry-runs to avoid filesystem side-effects.
    if !args.dry_run {
        if let Some(parent) = abs.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(error::internal)?;
        }
    }

    let req = WriteRequest {
        path: PathBuf::from(&path),
        mutation: Mutation::Create(body.clone()),
        expected_sha: None,
        dry_run: args.dry_run,
        tool_name: "journal_get_or_create_today",
        summary: format!("create journal entry {date}"),
        identity,
    };
    let outcome = ctx.pipeline.execute(req).await.map_err(map_write_error)?;
    let result = WriteResult::from_outcome(&outcome, args.dry_run);
    let value = serde_json::to_value(&result).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}

fn default_journal_body(date: &str) -> String {
    format!("---\ntags: [journal]\n---\n\n# {date}\n\n## Tasks\n\n## Notes\n")
}

/// Render the `daily` journal template for `date`, falling back to a built-in
/// body when the template is missing or fails to render. Shared by
/// `journal_get_or_create_today` and the create-if-missing path of
/// `journal_append` so both seed identical entries.
pub(crate) fn render_daily_body(ctx: &WriteCtx, date: &str) -> String {
    let mut vars: HashMap<&str, String> = HashMap::new();
    vars.insert("today", date.to_owned());
    vars.insert("date", date.to_owned());
    vars.insert("title", date.to_owned());
    ctx.templates
        .render("daily", &vars)
        .unwrap_or_else(|_| default_journal_body(date))
}

/// Whether `date`'s journal entry exists, checking the index first and then the
/// filesystem (force-indexing it if found on disk but missing from the index,
/// matching `run`'s stale-index fallback). Returns `false` only when the entry
/// is absent from both.
pub(crate) async fn journal_exists(ctx: &WriteCtx, date: &str) -> Result<bool, ErrorData> {
    let path = journal_path_for(date);
    if ctx
        .index
        .get_entity(&path)
        .await
        .map_err(error::internal)?
        .is_some()
    {
        return Ok(true);
    }
    let abs = ctx.root.path().join(&path);
    if abs.exists() {
        let rel = PathBuf::from(&path);
        if let Ok((entity, tasks)) = kbmcp_storage::parse_file(&ctx.root, &abs, &rel) {
            if let Err(e) = ctx.index.upsert_entity(&entity, &tasks).await {
                tracing::warn!(error = %e, path = %path, "failed to index journal file");
            }
        }
        return Ok(true);
    }
    Ok(false)
}
