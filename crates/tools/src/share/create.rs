use std::sync::Arc;

use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;
use sklad_storage::fs::Root;
use sklad_storage::kb::Kb;

use crate::error;
use crate::share::{ShareCtx, ShareView};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Vault path of the page to share, with or without the `.md` suffix
    /// (e.g. `reference/books/rust-book`). A directory-form entity resolves
    /// to its `index.md`.
    pub path: String,
    /// Free-text note recorded with the link — who it went to and why. Shown
    /// by `share_list` months later.
    #[serde(default)]
    pub label: Option<String>,
}

pub async fn run(
    ctx: &ShareCtx,
    kb: &Kb,
    root: &Arc<Root>,
    args: Args,
) -> Result<CallToolResult, ErrorData> {
    let requested = args.path.trim();
    if requested.is_empty() {
        return Err(error::invalid_args("path", "must not be empty"));
    }

    // Resolving here means a mint can only ever name a Markdown file the
    // snapshot lists: inside the KB and not excluded by the definition.
    let vault_path = root
        .resolve_markdown(requested)
        .filter(|p| kb.snapshot().has_file(p))
        .ok_or_else(|| {
            error::invalid_args(
                "path",
                "no Markdown page at that path inside the knowledge base",
            )
        })?;

    let label = args
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let record = ctx
        .store
        .issue(&vault_path, label)
        .await
        .map_err(error::internal)?;

    tracing::info!(
        share_id = %record.id,
        path = %record.path,
        "share link minted",
    );

    let value = serde_json::to_value(ShareView::new(&record, &ctx.public_base_url))
        .map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}
