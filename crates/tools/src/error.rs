use rmcp::ErrorData;
use rmcp::model::ErrorCode;
use serde_json::json;

/// Structured InvalidArgs error pointing at a specific field.
pub fn invalid_args(field: &str, message: &str) -> ErrorData {
    ErrorData::new(
        ErrorCode::INVALID_PARAMS,
        format!("invalid argument `{field}`: {message}"),
        Some(json!({
            "field": field,
            "reason": message,
        })),
    )
}

/// Wrap any `Display` error as an internal JSON-RPC error.
pub fn internal(err: impl std::fmt::Display) -> ErrorData {
    ErrorData::new(
        ErrorCode::INTERNAL_ERROR,
        format!("internal error: {err}"),
        None::<serde_json::Value>,
    )
}
