//! `kb_backlinks` — find entities whose body references a target entity, via
//! Obsidian wikilinks (`[[X]]`, `[[X|alias]]`, `[[X#section]]`) or markdown
//! links pointing at the target's path. Read-only; scans every entity body.

use std::sync::Arc;

use kbmcp_storage::index::Index;
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error;

const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 200;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// What to find references to: an entity path (`projects/foo.md`), a slug
    /// (`foo`), or a note title. Matched case-insensitively against wikilink
    /// targets and link paths.
    pub target: String,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct BacklinkHit {
    pub path: String,
    pub kind: String,
    pub slug: String,
    /// The matched link text(s) found in the body (deduplicated, capped).
    pub matches: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct BacklinksResult {
    pub items: Vec<BacklinkHit>,
}

pub async fn run(index: &Arc<Index>, args: Args) -> Result<CallToolResult, ErrorData> {
    let target_raw = args.target.trim();
    if target_raw.is_empty() {
        return Err(error::invalid_args("target", "must not be empty"));
    }
    let limit = args.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as usize;

    // The set of names a wikilink could use to reference the target: the raw
    // target, its `.md`-stripped form, and its basename.
    let stripped = target_raw.strip_suffix(".md").unwrap_or(target_raw);
    let basename = stripped.rsplit('/').next().unwrap_or(stripped);
    let candidates: Vec<String> = {
        let mut v = vec![
            target_raw.to_ascii_lowercase(),
            stripped.to_ascii_lowercase(),
            basename.to_ascii_lowercase(),
        ];
        v.sort();
        v.dedup();
        v
    };

    let entities = crate::kb::collect_all_entities(index)
        .await
        .map_err(error::internal)?;

    let mut items = Vec::new();
    for row in entities {
        // Don't report the target file as its own backlink.
        if row.path.eq_ignore_ascii_case(target_raw)
            || row.path.eq_ignore_ascii_case(&format!("{stripped}.md"))
        {
            continue;
        }
        let matches = find_references(&row.body_text, &candidates, target_raw, stripped);
        if !matches.is_empty() {
            items.push(BacklinkHit {
                path: row.path,
                kind: row.kind,
                slug: row.slug,
                matches,
            });
            if items.len() >= limit {
                break;
            }
        }
    }

    let value = serde_json::to_value(&BacklinksResult { items }).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}

/// Scan `body` for references to the target. Returns the distinct matched
/// strings (wikilink targets or link paths), capped at a small number.
fn find_references(
    body: &str,
    candidates: &[String],
    target_raw: &str,
    stripped: &str,
) -> Vec<String> {
    let mut hits: Vec<String> = Vec::new();
    let mut push = |s: String| {
        if !hits.iter().any(|h| h == &s) {
            hits.push(s);
        }
    };

    // Wikilinks: [[ ... ]]. Extract the target portion (before `|` or `#`).
    for (start, _) in body.match_indices("[[") {
        let rest = &body[start + 2..];
        let Some(end) = rest.find("]]") else { continue };
        let inner = &rest[..end];
        let link_target = inner
            .split(['|', '#'])
            .next()
            .unwrap_or(inner)
            .trim();
        let lc = link_target.to_ascii_lowercase();
        let lc_base = lc.rsplit('/').next().unwrap_or(&lc);
        if candidates.iter().any(|c| c == &lc || c == lc_base) {
            push(format!("[[{inner}]]"));
        }
    }

    // Markdown links pointing at the path: ](target) or ](target.md).
    for needle in [
        format!("]({target_raw})"),
        format!("]({stripped})"),
        format!("]({stripped}.md)"),
    ] {
        if body.contains(&needle) {
            push(needle);
        }
    }

    hits.truncate(8);
    hits
}
