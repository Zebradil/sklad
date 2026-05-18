use schemars::JsonSchema;
use serde::Serialize;

#[derive(Debug, Serialize, JsonSchema)]
pub struct Page<T> {
    pub items: Vec<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct EntitySummary {
    pub path: String,
    pub kind: String,
    pub slug: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub captured: Option<String>,
    pub tags: Vec<String>,
    pub mtime: String,
    pub blob_sha: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct EntityView {
    pub path: String,
    pub kind: String,
    pub slug: String,
    pub frontmatter: serde_json::Value,
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured: Option<serde_json::Value>,
    pub blob_sha: String,
    pub mtime: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct SearchHit {
    pub path: String,
    pub kind: String,
    pub slug: String,
    pub title: String,
    pub snippet: String,
    pub score: f64,
    pub blob_sha: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct TaskView {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id_marker: Option<String>,
    pub file_path: String,
    pub line_no: i64,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recurrence: Option<String>,
    pub tags: Vec<String>,
    pub done: bool,
    pub in_progress: bool,
    pub cancelled: bool,
}

pub fn mtime_to_iso(unix_secs: i64) -> String {
    jiff::Timestamp::from_second(unix_secs)
        .map(|t| t.to_string())
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned())
}

pub fn parse_tags(tags_json: &str) -> Vec<String> {
    serde_json::from_str(tags_json).unwrap_or_default()
}

/// Map the canonical 0..=4 priority integer to its enum label. Out-of-range
/// integers (which `TaskRow.priority` carries unconstrained from the DB)
/// return `None` so the view omits the field rather than emitting an
/// undocumented value like "unknown".
pub fn priority_label(p: i32) -> Option<&'static str> {
    match p {
        0 => Some("highest"),
        1 => Some("high"),
        2 => Some("medium"),
        3 => Some("low"),
        4 => Some("lowest"),
        _ => None,
    }
}

pub fn entity_summary(row: &kbmcp_storage::index::EntityRow) -> EntitySummary {
    EntitySummary {
        path: row.path.clone(),
        kind: row.kind.clone(),
        slug: row.slug.clone(),
        status: row.status.clone(),
        started: row.started.clone(),
        captured: row.captured.clone(),
        tags: parse_tags(&row.tags_json),
        mtime: mtime_to_iso(row.mtime),
        blob_sha: row.blob_sha.clone(),
    }
}

pub fn task_view(row: &kbmcp_storage::index::TaskRow) -> TaskView {
    TaskView {
        id_marker: row.id_marker.clone(),
        file_path: row.file_path.clone(),
        line_no: row.line_no,
        text: row.text_normalized.clone(),
        due: row.due.clone(),
        scheduled: row.scheduled.clone(),
        start: row.start.clone(),
        priority: row
            .priority
            .and_then(|p| priority_label(p).map(str::to_owned)),
        recurrence: row.recurrence.clone(),
        tags: parse_tags(&row.tags_json),
        done: row.done,
        in_progress: row.in_progress,
        cancelled: row.cancelled,
    }
}
