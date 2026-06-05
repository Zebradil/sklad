use std::sync::Arc;

use kbmcp_storage::index::{EntityRow, Index};
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::error;
use crate::structured;
use crate::views::{EntityView, mtime_to_iso};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Full path to the entity file (e.g. `projects/my-project.md`). Mutually exclusive with `kind`+`slug`.
    #[serde(default)]
    pub path: Option<String>,
    /// Entity kind (e.g. `person`). Use together with `slug`. Mutually exclusive with `path`.
    #[serde(default)]
    pub kind: Option<String>,
    /// Entity slug. Use together with `kind`. Mutually exclusive with `path`.
    #[serde(default)]
    pub slug: Option<String>,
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

    let row = match (path.as_deref(), kind.as_deref(), slug.as_deref()) {
        (Some(path), None, None) => index.get_entity(path).await.map_err(error::internal)?,
        (None, Some(kind), Some(slug)) => index
            .get_entity_by_kind_slug(kind, slug)
            .await
            .map_err(error::internal)?,
        _ => {
            return Err(error::invalid_args(
                "path|kind+slug",
                "provide either `path`, or both `kind` and `slug`",
            ));
        }
    };

    match row {
        None => Ok(CallToolResult::structured(serde_json::Value::Null)),
        Some(row) => {
            let view = row_to_view(&row)?;
            let value = serde_json::to_value(&view).map_err(error::internal)?;
            Ok(CallToolResult::structured(value))
        }
    }
}

pub fn row_to_view(row: &EntityRow) -> Result<EntityView, ErrorData> {
    let fm: serde_json::Value =
        serde_json::from_str(&row.frontmatter_json).map_err(error::internal)?;
    let structured = structured::for_kind(&row.kind, &row.body_text);

    Ok(EntityView {
        path: row.path.clone(),
        kind: row.kind.clone(),
        slug: row.slug.clone(),
        frontmatter: fm,
        body: row.body_text.clone(),
        structured,
        blob_sha: row.blob_sha.clone(),
        mtime: mtime_to_iso(row.mtime),
    })
}
