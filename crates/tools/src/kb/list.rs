use std::sync::Arc;

use kbmcp_domain::entity::Kind;
use kbmcp_storage::index::{Index, ListFilters, SortBy};
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::error;
use crate::views::{Page, entity_summary};

const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 200;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Entity kind to list. The aliases `project` and `area` expand to also
    /// include their directory-form (`project_dir`, `area_dir`). Use the
    /// explicit `project_dir`/`area_dir` values to opt out of expansion. Call
    /// `kb_kinds` to enumerate every kind with its description.
    ///
    /// Typed as a string (not a `$ref` enum) so MCP clients that don't resolve
    /// JSON-Schema `$defs` still send a valid value; the allowed values are
    /// pinned inline via `enum` (kept in sync with `Kind::ALL` by a test).
    #[schemars(extend("enum" = [
        "project", "project_dir", "task", "person", "area",
        "area_dir", "reference", "journal", "inbox", "template"
    ]))]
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

/// Expand `project` → ["project", "project_dir"] and `area` → ["area", "area_dir"].
/// Other kinds map to themselves. Returns the canonical filter set.
pub fn expand_kind_alias(kind: Kind) -> Vec<String> {
    match kind {
        Kind::Project => vec![Kind::Project.to_string(), Kind::ProjectDir.to_string()],
        Kind::Area => vec![Kind::Area.to_string(), Kind::AreaDir.to_string()],
        other => vec![other.to_string()],
    }
}

pub async fn run(index: &Arc<Index>, args: Args) -> Result<CallToolResult, ErrorData> {
    let kind = Kind::from_wire(args.kind.trim()).ok_or_else(|| {
        error::invalid_args(
            "kind",
            "unknown kind; call kb_kinds to enumerate valid values",
        )
    })?;
    let kinds = expand_kind_alias(kind);

    let limit = args.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as i64;

    let since = match args.since.as_deref() {
        None => None,
        Some(s) => {
            Some(crate::date::parse_since_date(s).map_err(|m| error::invalid_args("since", m))?)
        }
    };

    let sort_by = if kind == Kind::Inbox {
        SortBy::CapturedDesc
    } else {
        SortBy::Path
    };

    if let (Some(cursor), SortBy::CapturedDesc) = (args.cursor.as_deref(), sort_by) {
        error::validate_captured_desc_cursor(cursor)
            .map_err(|m| error::invalid_args("cursor", m))?;
    }

    let filters = ListFilters {
        status: args.status,
        tags: args.tags.unwrap_or_default(),
        since,
        sort_by,
    };

    let page = index
        .list_entities_in(&kinds, &filters, args.cursor.as_deref(), limit)
        .await
        .map_err(error::internal)?;

    let result = Page {
        items: page.items.iter().map(entity_summary).collect(),
        next_cursor: page.next_cursor,
    };
    let value = serde_json::to_value(&result).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}
