//! Shared scaffolding for v1 mutating tools.

pub mod context;
pub mod id;
pub mod response;
pub mod task_edit;

pub use context::WriteCtx;
pub use response::{WriteResult, map_write_error};

/// Render a tag list as a YAML inline array (`[]` when empty), quoting each
/// tag via JSON so values with special characters round-trip safely. Shared
/// by the entity-create tools (`projects`, `areas`, `reference`).
pub fn format_tags(tags: &[String]) -> String {
    if tags.is_empty() {
        "[]".to_owned()
    } else {
        let quoted: Vec<String> = tags
            .iter()
            .map(|t| serde_json::to_string(t).unwrap_or_else(|_| format!("{t:?}")))
            .collect();
        format!("[{}]", quoted.join(", "))
    }
}
