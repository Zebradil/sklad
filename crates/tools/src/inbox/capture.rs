use std::path::PathBuf;

use jiff::Timestamp;
use kbmcp_domain::slug::slugify;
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
    #[serde(default)]
    pub title: Option<String>,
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

    let now = Timestamp::now();
    let today = now
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .strftime("%Y-%m-%d")
        .to_string();

    let title = args
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            let first = args.body.lines().next().unwrap_or("").trim();
            let truncated: String = first.chars().take(40).collect();
            truncated
        });
    let slug_base = slugify(if title.is_empty() { "untitled" } else { &title });

    let path = find_free_inbox_path(ctx, &today, &slug_base).await;
    let body_text = build_body(&args, &now);

    if !args.dry_run {
        let parent = ctx.root.path().join("inbox");
        tokio::fs::create_dir_all(&parent)
            .await
            .map_err(error::internal)?;
    }

    let req = WriteRequest {
        path: PathBuf::from(&path),
        mutation: Mutation::Create(body_text.clone()),
        expected_sha: None,
        dry_run: args.dry_run,
        tool_name: "inbox_capture",
        summary: if title.is_empty() {
            "(no title)".into()
        } else {
            title.clone()
        },
        identity,
    };

    let outcome = ctx.pipeline.execute(req).await.map_err(map_write_error)?;
    let mut result = WriteResult::from_outcome(&outcome, args.dry_run);
    result.entity = Some(json!({
        "path": outcome.path,
        "title": title,
        "tags": args.tags,
    }));
    let value = serde_json::to_value(&result).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}

fn build_body(args: &Args, now: &Timestamp) -> String {
    let mut fm = format!("---\ncaptured: {now}\n");
    if !args.tags.is_empty() {
        let quoted: Vec<String> = args
            .tags
            .iter()
            .map(|t| serde_json::to_string(t).unwrap_or_else(|_| format!("{t:?}")))
            .collect();
        fm.push_str(&format!("tags: [{}]\n", quoted.join(", ")));
    }
    fm.push_str("---\n\n");
    fm.push_str(args.body.trim_end());
    fm.push('\n');
    fm
}

async fn find_free_inbox_path(ctx: &WriteCtx, today: &str, slug: &str) -> String {
    let base = format!("inbox/{today}-{slug}");
    let first = format!("{base}.md");
    if !tokio::fs::try_exists(ctx.root.path().join(&first))
        .await
        .unwrap_or(false)
    {
        return first;
    }
    for i in 1..1000 {
        let candidate = format!("{base}-{i}.md");
        if !tokio::fs::try_exists(ctx.root.path().join(&candidate))
            .await
            .unwrap_or(false)
        {
            return candidate;
        }
    }
    // Fall back to a timestamped suffix if 1000 collisions on the same day
    // (truly absurd — but still deterministic).
    format!("{base}-{}.md", Timestamp::now().as_nanosecond())
}
