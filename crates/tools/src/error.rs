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

/// Validate that a cursor matches the `CapturedDesc` storage format
/// (`N|{path}` for null-captured, `V{captured}|{path}` for valued).
///
/// Storage would otherwise raise a generic error that maps to `-32603`
/// internal — but a malformed cursor is client input, so callers should map
/// the `Err` here via [`invalid_args`] with `field="cursor"`.
pub fn validate_captured_desc_cursor(cursor: &str) -> Result<(), &'static str> {
    let malformed = "malformed cursor: expected `N|<path>` or `V<captured>|<path>`";
    if let Some(path) = cursor.strip_prefix("N|") {
        if path.is_empty() {
            return Err(malformed);
        }
        Ok(())
    } else if let Some(rest) = cursor.strip_prefix('V') {
        match rest.split_once('|') {
            Some((captured, path)) if !captured.is_empty() && !path.is_empty() => Ok(()),
            _ => Err(malformed),
        }
    } else {
        Err(malformed)
    }
}

/// Wrap any `Display` error as an internal JSON-RPC error.
pub fn internal(err: impl std::fmt::Display) -> ErrorData {
    ErrorData::new(
        ErrorCode::INTERNAL_ERROR,
        format!("internal error: {err}"),
        None::<serde_json::Value>,
    )
}

#[cfg(test)]
mod tests {
    use super::validate_captured_desc_cursor as v;

    #[test]
    fn accepts_documented_shapes() {
        assert!(v("N|some/path.md").is_ok());
        assert!(v("V2026-05-14T10:00:00Z|some/path.md").is_ok());
    }

    #[test]
    fn rejects_malformed_shapes() {
        assert!(v("").is_err());
        assert!(v("N|").is_err());
        assert!(v("V").is_err());
        assert!(v("V2026-05-14").is_err());
        assert!(v("V|path").is_err());
        assert!(v("V2026-05-14|").is_err());
        assert!(v("X|path").is_err());
    }
}
