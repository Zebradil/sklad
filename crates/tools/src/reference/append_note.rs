use std::path::PathBuf;

use kbmcp_storage::write::{Mutation, WriteRequest};
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::error;
use crate::projects::append_note::append_under_notes;
use crate::write::{WriteCtx, WriteResult, map_write_error};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Reference slug, possibly nested (e.g. `books/rust-book`).
    pub slug: String,
    pub text: String,
    #[serde(default)]
    pub expected_sha: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
}

pub async fn run(
    ctx: &WriteCtx,
    identity: kbmcp_auth::TokenIdentity,
    args: Args,
) -> Result<CallToolResult, ErrorData> {
    if args.text.trim().is_empty() {
        return Err(error::invalid_args("text", "must not be empty"));
    }
    let slug = args.slug.trim().trim_matches('/');
    if slug.is_empty() {
        return Err(error::invalid_args("slug", "must not be empty"));
    }
    let path = format!("reference/{slug}.md");
    let text = args.text.clone();

    let mutation = Mutation::Apply(Box::new(move |content: &str| {
        Ok(append_under_notes(content, &text))
    }));

    let req = WriteRequest {
        path: PathBuf::from(&path),
        mutation,
        expected_sha: args.expected_sha.clone(),
        dry_run: args.dry_run,
        tool_name: "reference_append_note",
        summary: format!("append note to {slug}"),
        identity,
    };
    let outcome = ctx.pipeline.execute(req).await.map_err(map_write_error)?;
    let result = WriteResult::from_outcome(&outcome, args.dry_run);
    let value = serde_json::to_value(&result).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}
