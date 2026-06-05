use std::path::PathBuf;

use kbmcp_domain::tasks::{Priority, parse_line};
use kbmcp_storage::write::{Mutation, WriteRequest};
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::date::validate_iso_date;
use crate::error;
use crate::write::id::nanoid12;
use crate::write::task_edit::{insert_under_tasks_heading, new_line};
use crate::write::{WriteCtx, WriteResult, map_write_error};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ByPathRef {
    pub path: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ByKindSlugRef {
    pub kind: String,
    pub slug: String,
}

/// A reference to the parent entity hosting the new task.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ParentRef {
    ByPath(ByPathRef),
    ByKindSlug(ByKindSlugRef),
}

/// Task priority, in descending urgency.
#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PriorityArg {
    Highest,
    High,
    Medium,
    Low,
    Lowest,
}

impl From<PriorityArg> for Priority {
    fn from(p: PriorityArg) -> Self {
        match p {
            PriorityArg::Highest => Priority::Highest,
            PriorityArg::High => Priority::High,
            PriorityArg::Medium => Priority::Medium,
            PriorityArg::Low => Priority::Low,
            PriorityArg::Lowest => Priority::Lowest,
        }
    }
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    pub parent: ParentRef,
    pub text: String,
    /// Due date, ISO 8601 `YYYY-MM-DD` (e.g. `2026-06-30`).
    #[serde(default)]
    #[schemars(extend("format" = "date"))]
    pub due: Option<String>,
    /// Scheduled date, ISO 8601 `YYYY-MM-DD` (e.g. `2026-06-30`).
    #[serde(default)]
    #[schemars(extend("format" = "date"))]
    pub scheduled: Option<String>,
    /// Start date, ISO 8601 `YYYY-MM-DD` (e.g. `2026-06-30`).
    #[serde(default)]
    #[schemars(extend("format" = "date"))]
    pub start: Option<String>,
    /// One of `highest`, `high`, `medium`, `low`, `lowest`.
    #[serde(default)]
    pub priority: Option<PriorityArg>,
    /// Recurrence rule: `every [N] <day|week|month|year>(s)`,
    /// e.g. `every day`, `every 2 weeks`, `every month`. Weekday names
    /// (e.g. `every monday`) are not supported.
    #[serde(default)]
    pub recurrence: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub dry_run: bool,
}

pub async fn run(
    ctx: &WriteCtx,
    identity: kbmcp_auth::TokenIdentity,
    args: Args,
) -> Result<CallToolResult, ErrorData> {
    if args.text.trim().is_empty() {
        return Err(error::invalid_args("text", "must not be empty"));
    }
    let priority = args.priority.map(Priority::from);
    if let Some(d) = &args.due {
        validate_iso_date(d).map_err(|m| error::invalid_args("due", m))?;
    }
    if let Some(d) = &args.scheduled {
        validate_iso_date(d).map_err(|m| error::invalid_args("scheduled", m))?;
    }
    if let Some(d) = &args.start {
        validate_iso_date(d).map_err(|m| error::invalid_args("start", m))?;
    }

    let path = resolve_parent(ctx, &args.parent).await?;
    let id = nanoid12().map_err(error::internal)?;
    let new_task_line = new_line(
        args.text.trim(),
        args.due.as_deref(),
        args.scheduled.as_deref(),
        args.start.as_deref(),
        priority,
        args.recurrence.as_deref(),
        &args.tags,
        &id,
    );

    let task_line_for_closure = new_task_line.clone();
    let mutation = Mutation::Apply(Box::new(move |content: &str| {
        Ok(insert_under_tasks_heading(content, &task_line_for_closure))
    }));

    let req = WriteRequest {
        path: PathBuf::from(&path),
        mutation,
        expected_sha: None,
        dry_run: args.dry_run,
        tool_name: "tasks.create",
        summary: format!("create task: {}", args.text.trim()),
        identity,
    };

    let outcome = ctx.pipeline.execute(req).await.map_err(map_write_error)?;

    let parsed = parse_line(&new_task_line).expect("task line we just built must parse");
    let mut task_json = task_view_json(&parsed, &path, 0);

    // Re-read to find the actual inserted line number.
    if !args.dry_run {
        let abs = ctx.root.path().join(&path);
        if let Ok(content) = tokio::fs::read_to_string(&abs).await {
            for (i, line) in content.lines().enumerate() {
                if let Some(pl) = parse_line(line) {
                    if pl.id_marker.as_deref() == Some(&id) {
                        task_json = task_view_json(&pl, &path, (i + 1) as i64);
                        break;
                    }
                }
            }
        }
    }

    let mut result = WriteResult::from_outcome(&outcome, args.dry_run);
    result.task = Some(task_json);
    result.id_marker = Some(id);
    let value = serde_json::to_value(&result).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}

pub(crate) async fn resolve_parent(
    ctx: &WriteCtx,
    parent: &ParentRef,
) -> Result<String, ErrorData> {
    match parent {
        ParentRef::ByPath(r) => Ok(r.path.clone()),
        ParentRef::ByKindSlug(r) => {
            let row = ctx
                .index
                .get_entity_by_kind_slug(&r.kind, &r.slug)
                .await
                .map_err(error::internal)?;
            row.map(|e| e.path).ok_or_else(|| {
                error::invalid_args(
                    "parent",
                    &format!("no entity with kind={} slug={}", r.kind, r.slug),
                )
            })
        }
    }
}

pub(crate) fn task_view_json(
    parsed: &kbmcp_domain::tasks::TaskLine,
    file_path: &str,
    line_no: i64,
) -> serde_json::Value {
    use crate::views::priority_label;
    serde_json::json!({
        "id_marker": parsed.id_marker,
        "file_path": file_path,
        "line_no": line_no,
        "text": parsed.text,
        "due": parsed.due,
        "scheduled": parsed.scheduled,
        "start": parsed.start,
        "priority": parsed.priority.and_then(|p| priority_label(p as i32).map(str::to_owned)),
        "recurrence": parsed.recurrence,
        "tags": parsed.tags,
        "done": parsed.done,
        "in_progress": parsed.in_progress,
        "cancelled": parsed.cancelled,
    })
}
