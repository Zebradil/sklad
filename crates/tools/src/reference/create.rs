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
    /// Optional slug. May contain `/` for nested reference notes
    /// (e.g. `books/rust-book`). Defaults to a slugified `title`.
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Optional Markdown body, appended verbatim below the rendered template.
    /// Headings keep their level, so a `## Section` nests under the note's
    /// `# Title` — unlike `reference_append_note`, which files text under a
    /// dated `### ` entry and demotes its headings to fit.
    #[serde(default)]
    pub body: Option<String>,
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
            let s = s.trim().trim_matches('/').to_owned();
            if s.is_empty() {
                return Err(error::invalid_args("slug", "must not be empty"));
            }
            // Slug becomes part of the path; reject traversal. The write
            // pipeline also guards this, but a clear arg error is friendlier.
            if s.split('/').any(|seg| seg == ".." || seg == ".") {
                return Err(error::invalid_args(
                    "slug",
                    "must not contain `.` or `..` segments",
                ));
            }
            s
        }
        None => slugify(&args.title),
    };
    let path = format!("reference/{slug}.md");

    let today = Timestamp::now()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .strftime("%Y-%m-%d")
        .to_string();

    let mut vars: HashMap<&str, String> = HashMap::new();
    vars.insert("title", args.title.clone());
    vars.insert("slug", slug.clone());
    vars.insert("today", today.clone());
    vars.insert("tags", crate::write::format_tags(&args.tags));

    let body = ctx
        .templates
        .render("reference", &vars)
        .unwrap_or_else(|_| default_reference_body(&args, &today));
    let body = crate::write::ensure_tags(&body, &args.tags);
    let body = match args
        .body
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty())
    {
        Some(extra) => format!("{}\n\n{extra}\n", body.trim_end()),
        None => body,
    };

    if !args.dry_run {
        if let Some(parent) = ctx.root.path().join(&path).parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(error::internal)?;
        }
    }

    let req = WriteRequest {
        path: PathBuf::from(&path),
        mutation: Mutation::Create(body),
        expected_sha: None,
        dry_run: args.dry_run,
        tool_name: "reference_create",
        summary: format!("create reference {slug}"),
        identity,
    };

    let outcome = ctx.pipeline.execute(req).await.map_err(map_write_error)?;
    let result = WriteResult::from_outcome(&outcome, args.dry_run);
    let value = serde_json::to_value(&result).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}

fn default_reference_body(args: &Args, today: &str) -> String {
    let tags = crate::write::format_tags(&args.tags);
    let mut body = String::new();
    body.push_str("---\n");
    body.push_str(&format!("tags: {tags}\n"));
    body.push_str(&format!("created: {today}\n"));
    body.push_str("---\n\n");
    body.push_str(&format!("# {}\n\n", args.title));
    body.push_str("## Notes\n");
    body
}
