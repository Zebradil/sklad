use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error;
use crate::share::{ShareCtx, ShareView};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Include revoked links. Off by default — revoked rows are kept as the
    /// historical record of what was shared, not as something to resend.
    #[serde(default)]
    pub include_revoked: bool,
}

#[derive(Serialize)]
struct Response {
    links: Vec<ShareView>,
}

pub async fn run(ctx: &ShareCtx, args: Args) -> Result<CallToolResult, ErrorData> {
    let records = ctx
        .store
        .list(!args.include_revoked)
        .await
        .map_err(error::internal)?;

    let links = records
        .iter()
        .map(|r| ShareView::new(r, &ctx.public_base_url))
        .collect();

    let value = serde_json::to_value(Response { links }).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}
