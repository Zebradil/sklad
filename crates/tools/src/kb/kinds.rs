//! `kb_kinds` — enumerate the kinds a client may pass to `kb_list` (and
//! filter on in `kb_search`), with their labels and descriptions from the
//! KB's definition.

use std::sync::Arc;

use kbmcp_storage::kb::Kb;
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use serde::Serialize;

use crate::error;

#[derive(Serialize)]
struct KindInfo {
    /// Canonical value to pass as `kb_list`'s `kind` argument.
    name: String,
    label: String,
    description: String,
}

#[derive(Serialize)]
struct KindsResponse {
    kinds: Vec<KindInfo>,
}

pub async fn run(kb: &Arc<Kb>) -> Result<CallToolResult, ErrorData> {
    let s = kb.snapshot();
    let kinds = s
        .framework
        .kinds()
        .iter()
        .map(|k| KindInfo {
            name: k.name.clone(),
            label: k.label.clone(),
            description: k.description.clone(),
        })
        .collect();
    let value = serde_json::to_value(&KindsResponse { kinds }).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}
