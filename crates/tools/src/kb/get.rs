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
#[serde(untagged, deny_unknown_fields)]
pub enum Args {
    ByPath { path: String },
    ByKindSlug { kind: String, slug: String },
}

pub async fn run(index: &Arc<Index>, args: Args) -> Result<CallToolResult, ErrorData> {
    let row = match args {
        Args::ByPath { path } => {
            let path = path.trim();
            if path.is_empty() {
                return Err(error::invalid_args("path", "must not be empty"));
            }
            index.get_entity(path).await.map_err(error::internal)?
        }
        Args::ByKindSlug { kind, slug } => {
            let kind = kind.trim();
            let slug = slug.trim();
            if kind.is_empty() {
                return Err(error::invalid_args("kind", "must not be empty"));
            }
            if slug.is_empty() {
                return Err(error::invalid_args("slug", "must not be empty"));
            }
            index
                .get_entity_by_kind_slug(kind, slug)
                .await
                .map_err(error::internal)?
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
