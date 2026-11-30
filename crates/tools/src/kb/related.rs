//! `kb_related` — documents near a source document: linked to it within two
//! hops, or sharing values of list-valued frontmatter keys such as `tags`.

use std::sync::Arc;

use kbmcp_storage::kb::Kb;
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error;
use crate::kb::arg;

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
    pub title: String,
    pub score: f64,
    /// `link:N` for graph distance N, `shared:KEY=VALUE` per shared value.
    pub reasons: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct RelatedResult {
    pub source_path: String,
    pub items: Vec<RelatedHit>,
}

pub async fn run(kb: &Arc<Kb>, args: Args) -> Result<CallToolResult, ErrorData> {
    let s = kb.snapshot();
    let (path, kind, slug) = (arg(args.path), arg(args.kind), arg(args.slug));
    let limit = args.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as usize;
    let source = crate::kb::lookup(&s, path.as_deref(), kind.as_deref(), slug.as_deref())?
        .ok_or_else(|| error::invalid_args("path|kind+slug", "source entity not found"))?;

    let items = s
        .index
        .related(&source.path, limit)
        .map_err(error::internal)?
        .into_iter()
        .map(|h| {
            let (kind, slug) = crate::kb::kind_slug(&s, &h.path);
            RelatedHit {
                path: h.path,
                kind,
                slug,
                title: h.title,
                score: h.score,
                reasons: h.reasons,
            }
        })
        .collect();
    let result = RelatedResult {
        source_path: source.path.clone(),
        items,
    };
    let value = serde_json::to_value(&result).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}
