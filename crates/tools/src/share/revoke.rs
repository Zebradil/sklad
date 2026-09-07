use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error;
use crate::share::ShareCtx;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Link id, as returned by `share_create` / `share_list`.
    pub id: String,
}

#[derive(Serialize)]
struct Response {
    id: String,
    /// `false` when the id was unknown or the link was already revoked —
    /// revoking twice is not an error.
    revoked: bool,
}

pub async fn run(ctx: &ShareCtx, args: Args) -> Result<CallToolResult, ErrorData> {
    let id = args.id.trim();
    if id.is_empty() {
        return Err(error::invalid_args("id", "must not be empty"));
    }

    let revoked = ctx.store.revoke(id).await.map_err(error::internal)?;
    if revoked {
        tracing::info!(share_id = %id, "share link revoked");
    }

    let value = serde_json::to_value(Response {
        id: id.to_owned(),
        revoked,
    })
    .map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}
