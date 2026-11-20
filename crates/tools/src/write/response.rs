use kbmcp_storage::write::{WriteError, WriteOutcome};
use rmcp::ErrorData;
use rmcp::model::ErrorCode;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::json;

/// Standard payload returned by mutating tools. `entity` (or `task`) is
/// carried as a `serde_json::Value` so each tool can plug in its own view.
#[derive(Debug, Serialize, JsonSchema)]
pub struct WriteResult {
    pub path: String,
    pub blob_sha: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    /// `false` means the commit is saved on the server but has not reached
    /// the git remote yet; other checkouts will not see it. Absent when
    /// nothing was committed or the server does not push.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pushed: Option<bool>,
    pub diff: String,
    pub dry_run: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<serde_json::Value>,
    /// Set by `tasks_update` and `tasks_create` so callers see the marker
    /// without parsing the diff.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id_marker: Option<String>,
    /// `tasks_complete` populates this with the recurrence continuation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_task: Option<serde_json::Value>,
}

impl WriteResult {
    pub fn from_read(path: String, blob_sha: String, dry_run: bool) -> Self {
        Self {
            path,
            blob_sha,
            commit_sha: None,
            pushed: None,
            diff: String::new(),
            dry_run,
            entity: None,
            task: None,
            id_marker: None,
            next_task: None,
        }
    }

    pub fn from_outcome(out: &WriteOutcome, dry_run: bool) -> Self {
        Self {
            path: out.path.clone(),
            blob_sha: out.new_blob_sha.clone(),
            commit_sha: out.commit_sha.clone(),
            pushed: out.pushed,
            diff: out.diff.clone(),
            dry_run,
            entity: None,
            task: None,
            id_marker: None,
            next_task: None,
        }
    }
}

/// Map a `WriteError` to a structured JSON-RPC `ErrorData`. Codes follow the
/// catalog the tests rely on:
///
/// - `-32001` PathDenied / NotFound (resource problems)
/// - `-32002` Conflict (optimistic concurrency)
/// - `-32003` PolicyViolation
/// - `-32004` Mutation
/// - `-32603` Internal
pub fn map_write_error(err: WriteError) -> ErrorData {
    match err {
        WriteError::PathDenied(msg) => ErrorData::new(
            ErrorCode(-32001),
            format!("path_denied: {msg}"),
            Some(json!({ "reason": "path_denied" })),
        ),
        WriteError::NotFound(msg) => ErrorData::new(
            ErrorCode(-32001),
            format!("not_found: {msg}"),
            Some(json!({ "reason": "not_found" })),
        ),
        WriteError::Conflict { current_sha } => ErrorData::new(
            ErrorCode(-32002),
            "conflict: file changed since expected_sha was read".to_owned(),
            Some(json!({ "reason": "conflict", "current_sha": current_sha })),
        ),
        WriteError::PolicyViolation {
            category,
            rule,
            line_no,
            redacted_match,
            redacted_excerpt,
        } => ErrorData::new(
            ErrorCode(-32003),
            format!(
                "policy_violation: {category} at line {line_no} (rule {rule}, match {redacted_match:?})"
            ),
            Some(json!({
                "reason": "policy_violation",
                "category": category,
                "rule": rule,
                "line_no": line_no,
                "redacted_match": redacted_match,
                "redacted_excerpt": redacted_excerpt,
            })),
        ),
        WriteError::Mutation(msg) => ErrorData::new(
            ErrorCode(-32004),
            format!("mutation: {msg}"),
            Some(json!({ "reason": "mutation" })),
        ),
        WriteError::Internal(msg) => ErrorData::new(
            ErrorCode::INTERNAL_ERROR,
            format!("internal: {msg}"),
            None::<serde_json::Value>,
        ),
    }
}

/// Stub-style structured error for tools registered but not implemented yet.
pub fn not_implemented(tool: &str, planned_phase: &str) -> ErrorData {
    ErrorData::new(
        ErrorCode(-32000),
        format!("not_implemented: {tool}"),
        Some(json!({
            "reason": "not_implemented",
            "tool": tool,
            "planned_phase": planned_phase,
        })),
    )
}
