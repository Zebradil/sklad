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
    let (path, _) = crate::write::entry_path(ctx.root.path(), "projects", slug);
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
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .strftime("%Y-%m-%d")
        .to_string();

    let mut lines: Vec<String> = content.lines().map(str::to_owned).collect();
    let entry = format!("### {today}\n\n{}", demote_headings(text).trim_end());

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
            if let Some(last) = lines.last()
                && !last.trim().is_empty()
            {
                lines.push(String::new());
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

/// Depth of the `### <date>` heading each appended entry is filed under.
const ENTRY_DEPTH: usize = 3;

/// Push the note's headings below `### <date>` so they stay inside the entry.
/// A caller-supplied `## Section` would otherwise be the "next `## `" the
/// insert scan looks for, and the following append would land between the old
/// date heading and its own body — silently reparenting it.
///
/// The shallowest heading becomes `####`; deeper ones keep their relative
/// depth. Lines inside fenced code blocks are untouched: `# comment` in a shell
/// snippet is not a heading.
fn demote_headings(text: &str) -> String {
    let mut fence: Option<String> = None;
    let levels: Vec<Option<usize>> = text
        .lines()
        .map(|line| match fence_marker(line) {
            Some(marker) => {
                match &fence {
                    Some(open) if marker.starts_with(open.as_str()) => fence = None,
                    Some(_) => {}
                    None => fence = Some(marker.to_owned()),
                }
                None
            }
            None if fence.is_some() => None,
            None => heading_level(line),
        })
        .collect();

    let Some(min) = levels.iter().flatten().copied().min() else {
        return text.to_owned();
    };
    if min > ENTRY_DEPTH {
        return text.to_owned();
    }
    let shift = ENTRY_DEPTH + 1 - min;

    let mut out = String::with_capacity(text.len() + levels.len() * shift);
    for (line, level) in text.lines().zip(&levels) {
        match level {
            // Markdown stops at `######`, so an already-deep heading stays put
            // rather than turning into literal `#######` text.
            Some(l) => {
                out.push_str(&"#".repeat((l + shift).min(6)));
                out.push_str(&line[*l..]);
            }
            None => out.push_str(line),
        }
        out.push('\n');
    }
    out
}

/// The ``` or ~~~ run opening or closing a fenced code block, if this line is one.
fn fence_marker(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    ['`', '~'].into_iter().find_map(|ch| {
        let n = trimmed.chars().take_while(|c| *c == ch).count();
        (n >= 3).then(|| &trimmed[..n])
    })
}

/// `#`-prefix depth of an ATX heading line, if this line is one.
fn heading_level(line: &str) -> Option<usize> {
    let n = line.chars().take_while(|c| *c == '#').count();
    if n == 0 || n > 6 {
        return None;
    }
    match line[n..].chars().next() {
        None | Some(' ') | Some('\t') => Some(n),
        Some(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bug this file's demotion exists to prevent: a second append used to
    /// land between the first entry's date heading and its body.
    #[test]
    fn second_append_does_not_reparent_the_first() {
        let start = "# Note\n\n";
        let first = append_under_notes(start, "## Why\n\nbecause\n");
        let both = append_under_notes(&first, "later thought\n");

        let notes_body: Vec<&str> = both
            .lines()
            .skip_while(|l| !l.starts_with("## Notes"))
            .collect();
        let why = notes_body.iter().position(|l| l.contains("Why")).unwrap();
        let later = notes_body
            .iter()
            .position(|l| l.contains("later thought"))
            .unwrap();
        assert!(
            why < later,
            "the first entry's body must stay above the newer entry:\n{both}"
        );
    }

    #[test]
    fn demotes_shallowest_heading_to_level_four() {
        let out = demote_headings("## A\n\ntext\n\n### B\n");
        assert_eq!(out, "#### A\n\ntext\n\n##### B\n");
    }

    #[test]
    fn leaves_already_nested_headings_alone() {
        let text = "#### A\n\n##### B\n";
        assert_eq!(demote_headings(text), text);
    }

    #[test]
    fn leaves_text_without_headings_alone() {
        let text = "plain note\n\nsecond paragraph\n";
        assert_eq!(demote_headings(text), text);
    }

    #[test]
    fn ignores_comments_inside_fenced_code() {
        let out = demote_headings("## A\n\n```bash\n# not a heading\nls\n```\n");
        assert!(out.contains("\n# not a heading\n"), "{out}");
        assert!(out.starts_with("#### A"), "{out}");
    }

    #[test]
    fn caps_demotion_at_six_hashes() {
        let out = demote_headings("# A\n\n###### B\n");
        assert_eq!(out, "#### A\n\n###### B\n");
    }

    #[test]
    fn hash_without_space_is_not_a_heading() {
        let text = "#nix is a tag\n";
        assert_eq!(demote_headings(text), text);
    }
}
