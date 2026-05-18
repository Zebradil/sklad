use std::sync::Arc;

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
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub cursor: Option<String>,
    /// Only items captured on or after this ISO date (YYYY-MM-DD).
    #[serde(default)]
    pub since: Option<String>,
}

pub async fn run(index: &Arc<Index>, args: Args) -> Result<CallToolResult, ErrorData> {
    let limit = args.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as i64;

    let since = match args.since.as_deref() {
        None => None,
        Some(s) => {
            Some(crate::date::parse_since_date(s).map_err(|m| error::invalid_args("since", m))?)
        }
    };

    if let Some(cursor) = args.cursor.as_deref() {
        error::validate_captured_desc_cursor(cursor)
            .map_err(|m| error::invalid_args("cursor", m))?;
    }

    let filters = ListFilters {
        status: None,
        tags: vec![],
        since,
        sort_by: SortBy::CapturedDesc,
    };

    let page = index
        .list_entities(Some("inbox"), &filters, args.cursor.as_deref(), limit)
        .await
        .map_err(error::internal)?;

    let result = Page {
        items: page.items.iter().map(entity_summary).collect(),
        next_cursor: page.next_cursor,
    };
    let value = serde_json::to_value(&result).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}
