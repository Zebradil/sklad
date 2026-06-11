use std::path::PathBuf;

use jiff::Timestamp;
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
    let slug = args.slug.trim();
    if slug.is_empty() {
        return Err(error::invalid_args("slug", "must not be empty"));
    }
    let path = format!("projects/{slug}.md");
    let text = args.text.clone();

    let mutation = Mutation::Apply(Box::new(move |content: &str| {
        Ok(append_under_notes(content, &text))
    }));

    let req = WriteRequest {
        path: PathBuf::from(&path),
        mutation,
        expected_sha: args.expected_sha.clone(),
        dry_run: args.dry_run,
        tool_name: "projects_append_note",
        summary: format!("append note to {slug}"),
        identity,
    };
    let outcome = ctx.pipeline.execute(req).await.map_err(map_write_error)?;
    let result = WriteResult::from_outcome(&outcome, args.dry_run);
    let value = serde_json::to_value(&result).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}

pub(crate) fn append_under_notes(content: &str, text: &str) -> String {
    let trailing_newline = content.ends_with('\n');
    let today = Timestamp::now()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .strftime("%Y-%m-%d")
        .to_string();

    let mut lines: Vec<String> = content.lines().map(str::to_owned).collect();
    let entry = format!("### {today}\n\n{}", text.trim_end());

    let notes_idx = lines
        .iter()
        .position(|l| l.trim_start().starts_with("## Notes"));

    let insert_at = match notes_idx {
        Some(idx) => {
            let next = lines[idx + 1..]
                .iter()
                .position(|l| l.trim_start().starts_with("## "))
                .map(|p| idx + 1 + p)
                .unwrap_or(lines.len());
            let mut insert = next;
            while insert > idx + 1
                && lines.get(insert - 1).map(|s| s.trim().is_empty()) == Some(true)
            {
                insert -= 1;
            }
            insert
        }
        None => {
            if let Some(last) = lines.last() {
                if !last.trim().is_empty() {
                    lines.push(String::new());
                }
            }
            lines.push("## Notes".to_owned());
            lines.push(String::new());
            lines.len()
        }
    };

    // Insert a blank line before the entry for separation when needed.
    let mut out_lines = lines;
    let prev_blank =
        insert_at > 0 && out_lines.get(insert_at - 1).map(|s| s.trim().is_empty()) == Some(true);
    let mut ins = insert_at;
    if !prev_blank {
        out_lines.insert(ins, String::new());
        ins += 1;
    }
    for (i, line) in entry.lines().enumerate() {
        out_lines.insert(ins + i, line.to_owned());
    }
    let mut out = out_lines.join("\n");
    if trailing_newline {
        out.push('\n');
    }
    out
}
