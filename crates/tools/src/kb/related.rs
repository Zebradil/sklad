//! `kb_related` — find entities related to a source entity by shared tags.
//! Read-only; ranks the rest of the KB by tag-overlap count (descending),
//! breaking ties by path.

use std::collections::HashSet;
use std::sync::Arc;

use kbmcp_storage::index::Index;
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error;
use crate::views::parse_tags;

const DEFAULT_LIMIT: u32 = 20;
const MAX_LIMIT: u32 = 100;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Source entity path (`projects/foo.md`). Mutually exclusive with `kind`+`slug`.
    #[serde(default)]
    pub path: Option<String>,
    /// Source entity kind. Use together with `slug`.
    #[serde(default)]
    pub kind: Option<String>,
    /// Source entity slug. Use together with `kind`.
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct RelatedHit {
    pub path: String,
    pub kind: String,
    pub slug: String,
    pub shared_tags: Vec<String>,
    pub shared_count: usize,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct RelatedResult {
    pub source_path: String,
    pub items: Vec<RelatedHit>,
}

pub async fn run(index: &Arc<Index>, args: Args) -> Result<CallToolResult, ErrorData> {
    let path = args
        .path
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let kind = args
        .kind
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let slug = args
        .slug
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let limit = args.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as usize;

    let source = match (path.as_deref(), kind.as_deref(), slug.as_deref()) {
        (Some(p), None, None) => index.get_entity(p).await.map_err(error::internal)?,
        (None, Some(k), Some(s)) => index
            .get_entity_by_kind_slug(k, s)
            .await
            .map_err(error::internal)?,
        _ => {
            return Err(error::invalid_args(
                "path|kind+slug",
                "provide either `path`, or both `kind` and `slug`",
            ));
        }
    };
    let source =
        source.ok_or_else(|| error::invalid_args("path|kind+slug", "source entity not found"))?;

    let source_tags: HashSet<String> = parse_tags(&source.tags_json)
        .into_iter()
        .map(|t| t.to_ascii_lowercase())
        .collect();

    let mut items: Vec<RelatedHit> = Vec::new();
    if !source_tags.is_empty() {
        let entities = crate::kb::collect_all_entities(index)
            .await
            .map_err(error::internal)?;
        for row in entities {
            if row.path == source.path {
                continue;
            }
            let mut shared: Vec<String> = parse_tags(&row.tags_json)
                .into_iter()
                .filter(|t| source_tags.contains(&t.to_ascii_lowercase()))
                .collect();
            if shared.is_empty() {
                continue;
            }
            shared.sort();
            shared.dedup();
            items.push(RelatedHit {
                path: row.path,
                kind: row.kind,
                slug: row.slug,
                shared_count: shared.len(),
                shared_tags: shared,
            });
        }
        // Rank: most shared tags first, then path for stable ordering.
        items.sort_by(|a, b| {
            b.shared_count
                .cmp(&a.shared_count)
                .then_with(|| a.path.cmp(&b.path))
        });
        items.truncate(limit);
    }

    let result = RelatedResult {
        source_path: source.path,
        items,
    };
    let value = serde_json::to_value(&result).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}
