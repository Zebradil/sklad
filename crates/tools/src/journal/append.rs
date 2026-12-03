use std::path::PathBuf;

use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;
use sklad_storage::write::{Mutation, WriteError, WriteRequest};

use crate::date::validate_iso_date;
use crate::error;
use crate::journal::today_in_tz;
use crate::write::{WriteCtx, WriteResult, map_write_error};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub heading: Option<String>,
    pub body: String,
    #[serde(default)]
    pub expected_sha: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
}

pub async fn run(
    ctx: &WriteCtx,
    identity: sklad_auth::TokenIdentity,
    args: Args,
) -> Result<CallToolResult, ErrorData> {
    if args.body.trim().is_empty() {
        return Err(error::invalid_args("body", "must not be empty"));
    }
    let date = match args.date {
        Some(s) => {
            validate_iso_date(&s).map_err(|m| error::invalid_args("date", m))?;
            s
        }
        None => today_in_tz(&ctx.journal_tz),
    };
    // Creates the day's entry when it doesn't exist yet, in the same commit.
    let entry = crate::journal::entry(&ctx.kb.snapshot(), &ctx.journal_kind, &date)?;
    let path = entry.path;
    let existed = entry.existing;

    // A fresh-day append with `expected_sha` is a contradiction: the caller
    // expected existing content to match. Surface a conflict rather than
    // silently creating the entry.
    if !existed && args.expected_sha.is_some() {
        return Err(map_write_error(WriteError::Conflict {
            current_sha: String::new(),
        }));
    }

    let heading = args.heading.clone();
    let body = args.body.clone();

    let (mutation, expected_sha, summary) = if existed {
        let mutation = Mutation::Apply(Box::new(move |content: &str| {
            Ok(append_to_journal(content, heading.as_deref(), &body))
        }));
        (
            mutation,
            args.expected_sha.clone(),
            format!("append to journal {date}"),
        )
    } else {
        // Seed from the kind's template and fold the appended note into it, so
        // create + append land as a single commit. The pipeline handles the
        // dry-run Create with no filesystem side effects.
        let content = append_to_journal(&entry.content, heading.as_deref(), &body);
        (
            Mutation::Create(content),
            None,
            format!("create journal entry {date}"),
        )
    };

    let req = WriteRequest {
        path: PathBuf::from(&path),
        mutation,
        expected_sha,
        dry_run: args.dry_run,
        tool_name: "journal_append",
        summary,
        identity,
    };

    let outcome = ctx.pipeline.execute(req).await.map_err(map_write_error)?;
    WriteResult::from_outcome(&outcome, args.dry_run).into_tool_result()
}

fn append_to_journal(content: &str, heading: Option<&str>, body: &str) -> String {
    let trailing_newline = content.ends_with('\n');
    let mut text = content.to_owned();

    if let Some(h) = heading {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        if !text.ends_with("\n\n") {
            text.push('\n');
        }
        text.push_str("## ");
        text.push_str(h);
        text.push_str("\n\n");
        text.push_str(body.trim_end());
        text.push('\n');
        return text;
    }

    // Default behavior: append under `## Notes`. Create the section if missing.
    let notes_idx = text.lines().position(|l| l.trim() == "## Notes");

    if notes_idx.is_none() {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        if !text.ends_with("\n\n") {
            text.push('\n');
        }
        text.push_str("## Notes\n\n");
        text.push_str(body.trim_end());
        text.push('\n');
        return text;
    }

    // Append at end-of-section (just before the next `## ` or EOF).
    let lines: Vec<&str> = text.lines().collect();
    let idx = notes_idx.unwrap();
    let end = lines[idx + 1..]
        .iter()
        .position(|l| l.trim_start().starts_with("## "))
        .map(|p| idx + 1 + p)
        .unwrap_or(lines.len());

    let mut insert_at = end;
    while insert_at > idx + 1 && lines.get(insert_at - 1).map(|s| s.trim().is_empty()) == Some(true)
    {
        insert_at -= 1;
    }

    let mut out_lines: Vec<String> = lines.iter().map(|s| (*s).to_owned()).collect();
    let entry = body.trim_end().to_owned();
    out_lines.insert(insert_at, entry);
    out_lines.insert(insert_at, String::new()); // blank line before entry
    let mut out = out_lines.join("\n");
    if trailing_newline {
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_under_notes() {
        let body = "# 2026-05-19\n\n## Tasks\n\n## Notes\n\nfirst\n";
        let out = append_to_journal(body, None, "second");
        assert!(out.contains("first\n\nsecond"));
    }

    #[test]
    fn creates_notes_section_if_missing() {
        let body = "# 2026-05-19\n\n## Tasks\n";
        let out = append_to_journal(body, None, "hello");
        assert!(out.contains("## Notes\n\nhello"));
    }

    #[test]
    fn a_longer_heading_is_not_the_notes_section() {
        let body = "# D\n\n## Notes and ideas\n\nidea\n\n## Notes\n\nfirst\n";
        let out = append_to_journal(body, None, "second");
        assert!(out.ends_with("## Notes\n\nfirst\n\nsecond\n"), "{out}");
        assert!(out.contains("idea\n\n## Notes\n"), "{out}");
    }

    #[test]
    fn appends_heading_block_at_end() {
        let body = "# 2026-05-19\n\n## Notes\nx\n";
        let out = append_to_journal(body, Some("Review"), "the day");
        assert!(out.ends_with("## Review\n\nthe day\n"));
    }
}
