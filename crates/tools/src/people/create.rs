use std::collections::HashMap;
use std::path::PathBuf;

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
    pub name: String,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub birthday: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
}

pub async fn run(
    ctx: &WriteCtx,
    identity: kbmcp_auth::TokenIdentity,
    args: Args,
) -> Result<CallToolResult, ErrorData> {
    if args.name.trim().is_empty() {
        return Err(error::invalid_args("name", "must not be empty"));
    }
    let slug = match args.slug.clone() {
        Some(s) => {
            let s = s.trim().to_owned();
            if s.is_empty() {
                return Err(error::invalid_args("slug", "must not be empty"));
            }
            s
        }
        None => slugify(&args.name),
    };
    let path = format!("people/{slug}.md");

    let mut vars: HashMap<&str, String> = HashMap::new();
    vars.insert("name", args.name.clone());
    vars.insert("slug", slug.clone());
    vars.insert("title", args.name.clone());
    vars.insert("tags", format_tags(&args.tags));
    vars.insert("birthday", args.birthday.clone().unwrap_or_default());

    let body = ctx
        .templates
        .render("person", &vars)
        .unwrap_or_else(|_| default_person_body(&args, &slug));

    if !args.dry_run {
        let parent = ctx.root.path().join("people");
        tokio::fs::create_dir_all(&parent)
            .await
            .map_err(error::internal)?;
    }

    let req = WriteRequest {
        path: PathBuf::from(&path),
        mutation: Mutation::Create(body),
        expected_sha: None,
        dry_run: args.dry_run,
        tool_name: "people_create",
        summary: format!("create person {slug}"),
        identity,
    };
    let outcome = ctx.pipeline.execute(req).await.map_err(map_write_error)?;
    let result = WriteResult::from_outcome(&outcome, args.dry_run);
    let value = serde_json::to_value(&result).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}

fn format_tags(tags: &[String]) -> String {
    if tags.is_empty() {
        "[]".to_owned()
    } else {
        let quoted: Vec<String> = tags
            .iter()
            .map(|t| serde_json::to_string(t).unwrap_or_else(|_| format!("{t:?}")))
            .collect();
        format!("[{}]", quoted.join(", "))
    }
}

fn default_person_body(args: &Args, slug: &str) -> String {
    let tags = format_tags(&args.tags);
    let mut body = String::new();
    body.push_str("---\n");
    body.push_str(&format!("tags: {tags}\n"));
    if let Some(bd) = &args.birthday {
        let quoted = serde_json::to_string(bd).unwrap_or_else(|_| format!("{bd:?}"));
        body.push_str(&format!("birthday: {quoted}\n"));
    }
    body.push_str("---\n\n");
    body.push_str(&format!("# {}\n\n", args.name));
    body.push_str(&format!("> slug: {slug}\n\n"));
    body.push_str("## Notes\n");
    body
}
