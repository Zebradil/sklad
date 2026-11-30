use std::sync::Arc;

use kbmcp_framework::Scope;
use kbmcp_storage::kb::Kb;
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::error;
use crate::views::{entity_summary, fm_str, tags};

const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 200;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Entity kind to list. Call `kb_kinds` to enumerate every kind with its
    /// description.
    ///
    /// Typed as a string (not a `$ref` enum) so MCP clients that don't resolve
    /// JSON-Schema `$defs` still send a valid value; the server fills in the
    /// allowed values from the KB's definition when it lists its tools.
    pub kind: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// ISO-8601 date (YYYY-MM-DD). Matches entities whose mtime is at or after
    /// the start of that day in UTC.
    #[serde(default)]
    pub since: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub cursor: Option<String>,
}

pub async fn run(kb: &Arc<Kb>, args: Args) -> Result<CallToolResult, ErrorData> {
    let s = kb.snapshot();
    let kind = args.kind.trim();
    crate::kb::known_kind(&s, "kind", kind)?;
    let limit = args.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as usize;
    let since = match args.since.as_deref() {
        None => None,
        Some(d) => {
            Some(crate::date::parse_since_date(d).map_err(|m| error::invalid_args("since", m))?)
        }
    };
    let want_tags = args.tags.unwrap_or_default();
    // `status` matches the kind's state field; a kind without one has none.
    let state = crate::kb::state_field(&s, kind);

    let items = crate::kb::entries(&s, kind, Scope::Live)
        .filter(|d| {
            args.status.is_none() || state.is_some_and(|field| fm_str(d, field) == args.status)
        })
        .filter(|d| {
            let have = tags(d);
            want_tags.iter().all(|t| have.contains(t))
        })
        .filter(|d| since.is_none_or(|t| s.mtime(&d.path) >= t))
        .map(|d| entity_summary(&s, d))
        .collect();
    let page = crate::kb::paginate(
        items,
        |e| e.path.clone(),
        args.cursor.clone(),
        Clone::clone,
        limit,
    );
    let value = serde_json::to_value(&page).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}
