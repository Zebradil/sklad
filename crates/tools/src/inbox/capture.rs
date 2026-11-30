use std::path::PathBuf;

use kbmcp_framework::{NewError, NewFile, NewOptions, slugify};
use kbmcp_storage::write::{Mutation, WriteRequest};
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use crate::error;
use crate::write::{WriteCtx, WriteResult, map_write_error};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Defaults to the first 40 characters of the body's first line.
    #[serde(default)]
    pub title: Option<String>,
    /// Markdown, written below the template.
    pub body: String,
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
    if args.body.trim().is_empty() {
        return Err(error::invalid_args("body", "must not be empty"));
    }
    let title = args
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            let first = args.body.lines().next().unwrap_or("").trim();
            first.chars().take(40).collect()
        });
    let slug = slugify(if title.is_empty() { "untitled" } else { &title });

    let file = free_unit(ctx, &title, &slug, &args.tags)?;
    let content = format!("{}\n\n{}\n", file.content.trim_end(), args.body.trim_end());

    let req = WriteRequest {
        path: PathBuf::from(&file.path),
        mutation: Mutation::Create(content),
        expected_sha: None,
        dry_run: args.dry_run,
        tool_name: "inbox_capture",
        summary: if title.is_empty() {
            "(no title)".into()
        } else {
            title
        },
        identity,
    };
    let outcome = ctx.pipeline.execute(req).await.map_err(map_write_error)?;
    WriteResult::from_outcome(&outcome, args.dry_run).into_tool_result()
}

/// A new unit of the inbox kind for `slug`, suffixing `-1`, `-2`, … while
/// the path is taken.
fn free_unit(
    ctx: &WriteCtx,
    title: &str,
    slug: &str,
    tags: &[String],
) -> Result<NewFile, ErrorData> {
    let s = ctx.kb.snapshot();
    let mut opts = NewOptions {
        now: crate::write::now_in(&ctx.journal_tz),
        bind: Default::default(),
        set: Vec::new(),
        path: None,
    };
    if !tags.is_empty() {
        opts.set.push(("tags".to_owned(), json!(tags)));
    }
    for i in 0..1000 {
        let candidate = match i {
            0 => slug.to_owned(),
            i => format!("{slug}-{i}"),
        };
        opts.bind.insert("slug".to_owned(), candidate);
        match s
            .framework
            .new_unit(&ctx.inbox_kind, title, &opts, &s.files)
        {
            Ok(file) if !file.existing => return Ok(file),
            Ok(_) | Err(NewError::Exists(_)) => continue,
            Err(e) => return Err(crate::write::new_error(e)),
        }
    }
    Err(error::invalid_args(
        "title",
        "no free inbox path for this title today",
    ))
}
