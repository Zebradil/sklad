//! `kb_edit` — ordered `str_replace` edits to one existing file, as one
//! commit, with the `sklad check` findings for the result.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;
use sklad_storage::write::{Mutation, MutationError, WriteRequest};

use crate::error;
use crate::write::{WriteCtx, WriteResult, map_write_error};

const MAX_EDITS: usize = 100;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    /// Exact text to replace; must occur exactly once in the file as the
    /// earlier edits left it.
    pub old_str: String,
    /// Its replacement; empty deletes it.
    pub new_str: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Vault-relative path of an existing markdown file.
    pub path: String,
    /// Applied in order; all or none.
    pub edits: Vec<Edit>,
    /// The `blob_sha` from `kb_read`; the edit fails with a conflict when the
    /// file has changed since.
    #[serde(default)]
    pub expected_sha: Option<String>,
    /// Return the diff without committing.
    #[serde(default)]
    pub dry_run: bool,
}

pub async fn run(
    ctx: &WriteCtx,
    identity: sklad_auth::TokenIdentity,
    args: Args,
) -> Result<CallToolResult, ErrorData> {
    if args.edits.is_empty() || args.edits.len() > MAX_EDITS {
        return Err(error::invalid_args(
            "edits",
            &format!("must hold 1 to {MAX_EDITS} edits"),
        ));
    }
    if let Some(i) = args.edits.iter().position(|e| e.old_str.is_empty()) {
        return Err(error::invalid_args(
            "edits",
            &format!("edit {}: old_str must not be empty", i + 1),
        ));
    }
    if !args.path.trim().ends_with(".md") {
        return Err(error::invalid_args(
            "path",
            "only markdown files can be edited",
        ));
    }
    let s = ctx.kb.snapshot();
    let path = crate::kb::walked(&s, &args.path)?;

    let result: Arc<Mutex<Option<String>>> = Arc::default();
    let slot = Arc::clone(&result);
    let edits = args.edits;
    let req = WriteRequest {
        path: PathBuf::from(&path),
        mutation: Mutation::Apply(Box::new(move |current: &str| {
            let next = apply(current, &edits).map_err(MutationError)?;
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(next.clone());
            Ok(next)
        })),
        expected_sha: args.expected_sha,
        dry_run: args.dry_run,
        tool_name: "kb_edit",
        summary: format!("edit {path}"),
        identity,
    };
    let outcome = ctx.pipeline.execute(req).await.map_err(map_write_error)?;
    let mut out = WriteResult::from_outcome(&outcome, args.dry_run);
    if let Some(content) = result.lock().unwrap_or_else(|e| e.into_inner()).as_deref() {
        out.violations = crate::write::check(&s, &path, content);
    }
    out.into_tool_result()
}

fn apply(content: &str, edits: &[Edit]) -> Result<String, String> {
    let mut text = content.to_owned();
    for (i, e) in edits.iter().enumerate() {
        match occurrences(&text, &e.old_str) {
            1 => text = text.replacen(&e.old_str, &e.new_str, 1),
            0 => return Err(format!("edit {}: old_str not found", i + 1)),
            n => {
                return Err(format!(
                    "edit {}: old_str occurs {n} times; include more surrounding text",
                    i + 1
                ));
            }
        }
    }
    Ok(text)
}

/// Occurrences of `needle` in `text`, overlapping ones included, so
/// "exactly once" means one possible place to apply the edit.
fn occurrences(text: &str, needle: &str) -> usize {
    let step = needle.chars().next().map_or(1, char::len_utf8);
    let mut count = 0;
    let mut from = 0;
    while let Some(i) = text[from..].find(needle) {
        count += 1;
        from += i + step;
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(old: &str, new: &str) -> Edit {
        Edit {
            old_str: old.to_owned(),
            new_str: new.to_owned(),
        }
    }

    #[test]
    fn edits_apply_in_order_and_each_must_match_once() {
        let text = "a b c\n";
        assert_eq!(
            apply(text, &[edit("a", "x a"), edit("x a b", "y")]).unwrap(),
            "y c\n"
        );
        assert_eq!(
            apply("a a", &[edit("a", "b")]).unwrap_err(),
            "edit 1: old_str occurs 2 times; include more surrounding text"
        );
        assert_eq!(
            apply(text, &[edit("b", ""), edit("b", "z")]).unwrap_err(),
            "edit 2: old_str not found"
        );
        // Overlapping matches count: two places this edit could apply.
        assert_eq!(occurrences("ab\r\nab\r\nab", "ab\r\nab"), 2);
        assert_eq!(occurrences("aaa", "aa"), 2);
        assert_eq!(occurrences("ééé", "éé"), 2);
        assert!(apply("ab\r\nab\r\nab", &[edit("ab\r\nab", "x")]).is_err());
    }
}
