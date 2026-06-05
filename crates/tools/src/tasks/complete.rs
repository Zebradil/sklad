use std::path::PathBuf;

use jiff::Timestamp;
use kbmcp_domain::tasks::parse_line;
use kbmcp_storage::write::{Mutation, MutationError, WriteRequest};
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::date::validate_iso_date;
use crate::error;
use crate::tasks::create::task_view_json;
use crate::write::id::nanoid12;
use crate::write::task_edit::{complete_line, next_occurrence, replace_line};
use crate::write::{WriteCtx, WriteResult, map_write_error};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    pub id_marker: String,
    pub expected_sha: String,
    /// Completion date, ISO 8601 `YYYY-MM-DD` (e.g. `2026-06-30`). Defaults to today (UTC).
    #[serde(default)]
    #[schemars(extend("format" = "date"))]
    pub done_date: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub path: Option<String>,
}

pub async fn run(
    ctx: &WriteCtx,
    identity: kbmcp_auth::TokenIdentity,
    args: Args,
) -> Result<CallToolResult, ErrorData> {
    if let Some(d) = &args.done_date {
        validate_iso_date(d).map_err(|m| error::invalid_args("done_date", m))?;
    }

    let parent_path = match args.path.as_deref() {
        Some(p) => p.to_owned(),
        None => crate::tasks::update::find_task_parent_path(ctx, &args.id_marker).await?,
    };

    let done_date = args.done_date.clone().unwrap_or_else(today_utc);
    let id_marker = args.id_marker.clone();

    let next_marker = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
    let next_marker_clone = next_marker.clone();
    let done_date_clone = done_date.clone();

    let mutation = Mutation::Apply(Box::new(move |content: &str| {
        let mut hit: Option<(usize, kbmcp_domain::tasks::TaskLine)> = None;
        for (i, line) in content.lines().enumerate() {
            if let Some(parsed) = parse_line(line) {
                if parsed.id_marker.as_deref() == Some(id_marker.as_str()) {
                    hit = Some((i + 1, parsed));
                    break;
                }
            }
        }
        let (line_no, original) =
            hit.ok_or_else(|| MutationError(format!("task with id_marker {id_marker} not found")))?;

        let completed = complete_line(&original, &done_date_clone);
        let mut new_content = replace_line(content, line_no, &completed);

        if let Some(rule) = &original.recurrence {
            let base = original.due.as_deref().unwrap_or(&done_date_clone);
            if let Some(next_date) = next_occurrence(rule, base) {
                // Build the next-occurrence line: clone the prior dates but
                // shifted forward; preserve recurrence + a fresh id_marker.
                let fresh_id =
                    nanoid12().map_err(|e| MutationError(format!("RNG failure: {e}")))?;
                let next_line = build_next_line(&original, &next_date, &fresh_id);
                next_marker_clone.lock().unwrap().replace(fresh_id);
                // Insert the next line immediately above the completed line.
                new_content = insert_before_line(&new_content, line_no, &next_line);
            }
        }
        Ok(new_content)
    }));

    let req = WriteRequest {
        path: PathBuf::from(&parent_path),
        mutation,
        expected_sha: Some(args.expected_sha),
        dry_run: args.dry_run,
        tool_name: "tasks.complete",
        summary: format!("complete task {}", args.id_marker),
        identity,
    };

    let outcome = ctx.pipeline.execute(req).await.map_err(map_write_error)?;

    let mut result = WriteResult::from_outcome(&outcome, args.dry_run);
    result.id_marker = Some(args.id_marker.clone());

    if !args.dry_run {
        let abs = ctx.root.path().join(&parent_path);
        if let Ok(content) = tokio::fs::read_to_string(&abs).await {
            for (i, line) in content.lines().enumerate() {
                if let Some(parsed) = parse_line(line) {
                    if parsed.id_marker.as_deref() == Some(args.id_marker.as_str()) {
                        result.task = Some(task_view_json(&parsed, &parent_path, (i + 1) as i64));
                    } else if next_marker
                        .lock()
                        .unwrap()
                        .as_deref()
                        .is_some_and(|m| parsed.id_marker.as_deref() == Some(m))
                    {
                        result.next_task =
                            Some(task_view_json(&parsed, &parent_path, (i + 1) as i64));
                    }
                }
            }
        }
    }

    let value = serde_json::to_value(&result).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}

fn today_utc() -> String {
    Timestamp::now()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .strftime("%Y-%m-%d")
        .to_string()
}

fn build_next_line(
    original: &kbmcp_domain::tasks::TaskLine,
    next_due: &str,
    fresh_id: &str,
) -> String {
    use crate::write::task_edit::new_line;
    // Only carry the due date forward if the original task had one; tasks
    // without a due date stay due-dateless on recurrence.
    let due = original.due.as_ref().map(|_| next_due);
    new_line(
        &original.text,
        due,
        original.scheduled.as_deref(),
        original.start.as_deref(),
        original.priority,
        original.recurrence.as_deref(),
        &original.tags,
        fresh_id,
    )
}

fn insert_before_line(content: &str, line_no: usize, new_line: &str) -> String {
    let trailing_newline = content.ends_with('\n');
    let mut lines: Vec<String> = content.lines().map(str::to_owned).collect();
    let insert_at = line_no.saturating_sub(1).min(lines.len());
    lines.insert(insert_at, new_line.to_owned());
    let mut out = lines.join("\n");
    if trailing_newline {
        out.push('\n');
    }
    out
}
