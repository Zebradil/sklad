use std::sync::Arc;

use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;
use sklad_core::{Op, Where};
use sklad_retrieval::SearchQuery;
use sklad_storage::kb::Kb;

use crate::error;
use crate::views::{Page, SearchHit};

const DEFAULT_LIMIT: u32 = 20;
const MAX_LIMIT: u32 = 100;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Free-text query. Terms are stemmed; a section matching more of them
    /// ranks higher.
    pub query: String,
    /// Optional list of kinds to filter by (call `kb_kinds` for the list).
    #[serde(default)]
    pub kinds: Option<Vec<String>>,
    /// Optional list of tags; a document must carry every one.
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// Optional state filter (e.g. `active`): matches the state field of
    /// each kind that has one (`status`, `state`, …); kinds without a state
    /// drop out.
    #[serde(default)]
    pub status: Option<String>,
    /// Also search notes under the archive prefix (default: false).
    #[serde(default)]
    pub include_archived: bool,
    /// Max results (default 20, max 100).
    #[serde(default)]
    pub limit: Option<u32>,
    /// Reserved for future use; cursor pagination is not implemented for
    /// search because rankings change as the index changes.
    #[serde(default)]
    pub cursor: Option<String>,
}

pub async fn run(kb: &Arc<Kb>, args: Args) -> Result<CallToolResult, ErrorData> {
    if args.query.trim().is_empty() {
        return Err(error::invalid_args("query", "must not be empty"));
    }
    let limit = args.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as usize;
    let s = kb.snapshot();

    let kinds = args.kinds.unwrap_or_default();
    for kind in &kinds {
        crate::kb::known_kind(&s, "kinds", kind)?;
    }
    let Some(mut filter) =
        crate::kb::scope_filter(&s, &kinds, args.status.as_deref(), args.include_archived)
    else {
        let empty = Page::<SearchHit> {
            items: Vec::new(),
            next_cursor: None,
        };
        return Ok(CallToolResult::structured(
            serde_json::to_value(&empty).map_err(error::internal)?,
        ));
    };
    for tag in args.tags.unwrap_or_default() {
        filter.where_.push(Where {
            key: "tags".to_owned(),
            op: Op::Eq,
            value: tag.into(),
        });
    }

    let hits = s
        .index
        .search(&SearchQuery {
            text: args.query,
            filter,
            limit,
            per_doc: Some(3),
        })
        .map_err(|e| error::invalid_args("filter", &e.to_string()))?;

    let items: Vec<SearchHit> = hits
        .into_iter()
        .map(|h| {
            let (kind, slug) = crate::kb::kind_slug(&s, &h.path);
            SearchHit {
                blob_sha: s
                    .doc(&h.path)
                    .map(|d| d.blob_sha.clone())
                    .unwrap_or_default(),
                title: h.title,
                path: h.path,
                kind,
                slug,
                heading: h.heading,
                lines: h.lines,
                snippet: h.snippet,
                score: h.score,
            }
        })
        .collect();

    let page = Page {
        items,
        next_cursor: None,
    };
    let value = serde_json::to_value(&page).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}
