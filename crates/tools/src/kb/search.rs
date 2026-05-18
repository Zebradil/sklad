use std::sync::Arc;

use kbmcp_storage::index::{Index, SearchFilters};
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::error;
use crate::views::{Page, SearchHit};

const DEFAULT_LIMIT: u32 = 20;
const MAX_LIMIT: u32 = 100;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Free-text query. Tokens are AND-ed together.
    pub query: String,
    /// Optional list of `Kind` strings to filter by (e.g. `project`, `journal`).
    #[serde(default)]
    pub kinds: Option<Vec<String>>,
    /// Optional list of tags. Each tag is matched on the entity's combined tag set.
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// Optional `status` field filter (e.g. `active`).
    #[serde(default)]
    pub status: Option<String>,
    /// Max results (default 20, max 100).
    #[serde(default)]
    pub limit: Option<u32>,
    /// Reserved for future use; cursor pagination is not yet implemented for
    /// search because FTS5 result rankings change as the index changes.
    #[serde(default)]
    pub cursor: Option<String>,
}

pub async fn run(index: &Arc<Index>, args: Args) -> Result<CallToolResult, ErrorData> {
    if args.query.trim().is_empty() {
        return Err(error::invalid_args("query", "must not be empty"));
    }

    let limit = args.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as i64;

    let filters = SearchFilters {
        kinds: args.kinds.unwrap_or_default(),
        status: args.status,
        tags: args.tags.unwrap_or_default(),
    };

    let hits = index
        .search(&args.query, &filters, limit)
        .await
        .map_err(error::internal)?;

    let items: Vec<SearchHit> = hits
        .into_iter()
        .map(|h| SearchHit {
            // Storage does not surface a heading-derived title yet, so we
            // always use the slug here.
            title: h.slug.clone(),
            path: h.path,
            kind: h.kind,
            slug: h.slug,
            snippet: h.snippet,
            score: h.rank,
            blob_sha: h.blob_sha,
        })
        .collect();

    let page = Page {
        items,
        next_cursor: None,
    };

    let value = serde_json::to_value(&page).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}
