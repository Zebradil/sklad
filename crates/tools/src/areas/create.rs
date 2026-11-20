use std::collections::HashMap;
use std::path::PathBuf;

use jiff::Timestamp;
use kbmcp_domain::slug::slugify;
use kbmcp_storage::write::{Mutation, WriteRequest};
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::error;
use crate::write::{WriteCtx, WriteResult, map_write_error};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    pub title: String,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub dry_run: bool,
}

pub async fn run(
    ctx: &WriteCtx,
    identity: kbmcp_auth::TokenIdentity,
    args: Args,
) -> Result<CallToolResult, ErrorData> {
    if args.title.trim().is_empty() {
        return Err(error::invalid_args("title", "must not be empty"));
    }
    let slug = match args.slug.clone() {
        Some(s) => {
            let s = s.trim().to_owned();
            if s.is_empty() {
                return Err(error::invalid_args("slug", "must not be empty"));
            }
            s
        }
        None => slugify(&args.title),
    };
    let (path, is_folder) = crate::write::entry_path(ctx.root.path(), "areas", &slug);
    if is_folder {
        return Err(error::invalid_args(
            "slug",
            &format!("areas/{slug}/ already exists as a folder"),
        ));
    }

    let today = Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .strftime("%Y-%m-%d")
        .to_string();

    let mut vars: HashMap<&str, String> = HashMap::new();
    vars.insert("title", args.title.clone());
    vars.insert("slug", slug.clone());
    vars.insert("today", today.clone());
    vars.insert("tags", crate::write::format_tags(&args.tags));

    let body = ctx
        .templates
        .render("area", &vars)
        .unwrap_or_else(|_| default_area_body(&args, &slug, &today));
    let body = crate::write::ensure_tags(&body, &args.tags);

    if !args.dry_run {
        let parent = ctx.root.path().join("areas");
        tokio::fs::create_dir_all(&parent)
            .await
            .map_err(error::internal)?;
    }

    let req = WriteRequest {
        path: PathBuf::from(&path),
        mutation: Mutation::Create(body),
        expected_sha: None,
        dry_run: args.dry_run,
        tool_name: "areas_create",
        summary: format!("create area {slug}"),
        identity,
    };

    let outcome = ctx.pipeline.execute(req).await.map_err(map_write_error)?;
    let result = WriteResult::from_outcome(&outcome, args.dry_run);
    let value = serde_json::to_value(&result).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}

fn default_area_body(args: &Args, slug: &str, today: &str) -> String {
    let tags = crate::write::format_tags(&args.tags);
    let mut body = String::new();
    body.push_str("---\n");
    body.push_str("status: active\n");
    body.push_str(&format!("tags: {tags}\n"));
    body.push_str(&format!("started: {today}\n"));
    body.push_str("---\n\n");
    body.push_str(&format!("# {}\n\n", args.title));
    body.push_str(&format!("> slug: {slug}\n\n"));
    body.push_str("## Tasks\n\n");
    body.push_str("## Notes\n");
    body
}
