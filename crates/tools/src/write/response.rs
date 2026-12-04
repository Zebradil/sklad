use rmcp::ErrorData;
use rmcp::model::ErrorCode;
use serde::Serialize;
use serde_json::json;
use sklad_framework::Violation;
use sklad_storage::write::{WriteError, WriteOutcome};

/// Standard payload returned by mutating tools.
#[derive(Debug, Serialize)]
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
    /// Tool-specific detail, such as where `archive_move` put the file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity: Option<serde_json::Value>,
    /// `sklad check` findings for the file as written (or as it would be,
    /// under `dry_run`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<Violation>,
}

impl WriteResult {
    pub fn from_outcome(out: &WriteOutcome, dry_run: bool) -> Self {
        Self {
            path: out.path.clone(),
            blob_sha: out.new_blob_sha.clone(),
            commit_sha: out.commit_sha.clone(),
            pushed: out.pushed,
            diff: out.diff.clone(),
            dry_run,
            entity: None,
            violations: Vec::new(),
        }
    }

    pub fn into_tool_result(self) -> Result<rmcp::model::CallToolResult, ErrorData> {
        let value = serde_json::to_value(&self).map_err(crate::error::internal)?;
        Ok(rmcp::model::CallToolResult::structured(value))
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
