use std::collections::HashMap;
use std::path::PathBuf;

use kbmcp_domain::slug::slugify;
use kbmcp_storage::write::{Mutation, WriteRequest};
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::date::validate_iso_date;
use crate::error;
use crate::write::{
    WriteCtx, WriteResult, ensure_frontmatter_field, ensure_tags, format_tags, has_placeholder,
    map_write_error,
};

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
    if let Some(bd) = &args.birthday {
        validate_iso_date(bd).map_err(|m| error::invalid_args("birthday", m))?;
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

    let raw_template = ctx.templates.get("person").unwrap_or_default();
    let body = ctx
        .templates
        .render("person", &vars)
        .unwrap_or_else(|_| default_person_body(&args, &slug));
    let body = ensure_tags(&body, &args.tags);
    // A template with `{{birthday}}` already routes the argument in.
    let birthday = match has_placeholder(&raw_template, "birthday") {
        true => String::new(),
        false => quoted_birthday(&args.birthday),
    };
    let body = ensure_frontmatter_field(&body, "birthday", &birthday);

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

/// YAML-safe rendering of the optional `birthday`, empty when unset.
fn quoted_birthday(birthday: &Option<String>) -> String {
    birthday
        .as_deref()
        .map(|bd| serde_json::to_string(bd).unwrap_or_else(|_| format!("{bd:?}")))
        .unwrap_or_default()
}

fn default_person_body(args: &Args, slug: &str) -> String {
    let tags = format_tags(&args.tags);
    let mut body = String::new();
    body.push_str("---\n");
    body.push_str(&format!("tags: {tags}\n"));
    let birthday = quoted_birthday(&args.birthday);
    if !birthday.is_empty() {
        body.push_str(&format!("birthday: {birthday}\n"));
    }
    body.push_str("---\n\n");
    body.push_str(&format!("# {}\n\n", args.name));
    body.push_str(&format!("> slug: {slug}\n\n"));
    body.push_str("## Notes\n");
    body
}
