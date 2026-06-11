use std::path::PathBuf;

use kbmcp_domain::tasks::parse_line;
use kbmcp_storage::write::{Mutation, MutationError, WriteRequest};
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::date::validate_iso_date;
use crate::error;
use crate::tasks::create::{PriorityArg, task_view_json};
use crate::write::id::nanoid12;
use crate::write::task_edit::{TaskPatch, replace_line, rewrite_line};
use crate::write::{WriteCtx, WriteResult, map_write_error};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Patch {
    #[serde(default)]
    pub text: Option<String>,
    /// `null` clears, missing leaves untouched.
    /// `null` clears; ISO 8601 `YYYY-MM-DD` (e.g. `2026-06-30`).
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schemars(extend("format" = "date"))]
    pub due: Option<Option<String>>,
    /// `null` clears; ISO 8601 `YYYY-MM-DD` (e.g. `2026-06-30`).
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schemars(extend("format" = "date"))]
    pub scheduled: Option<Option<String>>,
    /// `null` clears; ISO 8601 `YYYY-MM-DD` (e.g. `2026-06-30`).
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schemars(extend("format" = "date"))]
    pub start: Option<Option<String>>,
    /// `null` clears; one of `highest`, `high`, `medium`, `low`, `lowest`.
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub priority: Option<Option<PriorityArg>>,
    /// `null` clears. Recurrence rule: `every [N] <day|week|month|year>(s)`,
    /// e.g. `every day`, `every 2 weeks`. Weekday names not supported.
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub recurrence: Option<Option<String>>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
}

fn deserialize_double_option<'de, D, T>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    Ok(Some(Option::deserialize(de)?))
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    pub id_marker: String,
    pub patch: Patch,
    pub expected_sha: String,
    #[serde(default)]
    pub dry_run: bool,
    /// Optional path hint. If omitted, the index is searched.
    #[serde(default)]
    pub path: Option<String>,
}

pub async fn run(
    ctx: &WriteCtx,
    identity: kbmcp_auth::TokenIdentity,
    args: Args,
) -> Result<CallToolResult, ErrorData> {
    // Pre-validate all patch fields before paying for I/O.
    let priority_opt = args
        .patch
        .priority
        .map(|inner| inner.map(kbmcp_domain::tasks::Priority::from));
    if let Some(Some(d)) = &args.patch.due {
        validate_iso_date(d).map_err(|m| error::invalid_args("patch.due", m))?;
    }
    if let Some(Some(d)) = &args.patch.scheduled {
        validate_iso_date(d).map_err(|m| error::invalid_args("patch.scheduled", m))?;
    }
    if let Some(Some(d)) = &args.patch.start {
        validate_iso_date(d).map_err(|m| error::invalid_args("patch.start", m))?;
    }

    let parent_path = match args.path.as_deref() {
        Some(p) => p.to_owned(),
        None => find_task_parent_path(ctx, &args.id_marker).await?,
    };

    let patch = TaskPatch {
        text: args.patch.text.clone(),
        due: args.patch.due.clone(),
        scheduled: args.patch.scheduled.clone(),
        start: args.patch.start.clone(),
        priority: priority_opt,
        recurrence: args.patch.recurrence.clone(),
        tags: args.patch.tags.clone(),
    };

    let id_marker = args.id_marker.clone();
    let backfilled = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
    let backfilled_clone = backfilled.clone();

    let mutation = Mutation::Apply(Box::new(move |content: &str| {
        // Find the line.
        let mut hit: Option<(usize, kbmcp_domain::tasks::TaskLine)> = None;
        for (i, line) in content.lines().enumerate() {
            if let Some(parsed) = parse_line(line) {
                if parsed.id_marker.as_deref() == Some(id_marker.as_str()) {
                    hit = Some((i + 1, parsed));
                    break;
                }
            }
        }
        let (line_no, mut original) =
            hit.ok_or_else(|| MutationError(format!("task with id_marker {id_marker} not found")))?;

        // Backfill is unnecessary here (we found by marker); the field exists
        // by construction. Backfill logic only applies when the caller locates
        // the line some other way — we still emit `id_marker` in the response.
        if original.id_marker.is_none() {
            let fresh = nanoid12().map_err(|e| MutationError(format!("RNG failure: {e}")))?;
            original.id_marker = Some(fresh.clone());
            backfilled_clone.lock().unwrap().replace(fresh);
        }

        let new_line = rewrite_line(&original, &patch);
        Ok(replace_line(content, line_no, &new_line))
    }));

    let req = WriteRequest {
        path: PathBuf::from(&parent_path),
        mutation,
        expected_sha: Some(args.expected_sha),
        dry_run: args.dry_run,
        tool_name: "tasks_update",
        summary: format!("update task {}", args.id_marker),
        identity,
    };

    let outcome = ctx.pipeline.execute(req).await.map_err(map_write_error)?;

    let effective_marker = backfilled
        .lock()
        .unwrap()
        .clone()
        .unwrap_or_else(|| args.id_marker.clone());

    let mut result = WriteResult::from_outcome(&outcome, args.dry_run);
    result.id_marker = Some(effective_marker.clone());

    // Re-read to project the new task view.
    if !args.dry_run {
        let abs = ctx.root.path().join(&parent_path);
        if let Ok(content) = tokio::fs::read_to_string(&abs).await {
            for (i, line) in content.lines().enumerate() {
                if let Some(parsed) = parse_line(line) {
                    if parsed.id_marker.as_deref() == Some(effective_marker.as_str()) {
                        result.task = Some(task_view_json(&parsed, &parent_path, (i + 1) as i64));
                        break;
                    }
                }
            }
        }
    }

    let value = serde_json::to_value(&result).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}

pub(crate) async fn find_task_parent_path(
    ctx: &WriteCtx,
    marker: &str,
) -> Result<String, ErrorData> {
    // No dedicated index method — do a brute-force scan of all entity paths
    // and parse lines looking for the matching id_marker. For a v1
    // single-user KB this is more than fast enough; an optimized lookup can
    // arrive later.
    let paths = ctx
        .index
        .all_entity_paths()
        .await
        .map_err(error::internal)?;
    for p in paths {
        let abs = ctx.root.path().join(&p);
        let Ok(content) = tokio::fs::read_to_string(&abs).await else {
            continue;
        };
        for line in content.lines() {
            if let Some(parsed) = parse_line(line) {
                if parsed.id_marker.as_deref() == Some(marker) {
                    return Ok(p);
                }
            }
        }
    }
    Err(error::invalid_args(
        "id_marker",
        "no task with this marker found in the KB",
    ))
}
