//! `kb_grep` — a regex over the lines of every markdown file the definition
//! does not exclude.

use regex::RegexBuilder;
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sklad_core::Filter;
use sklad_storage::kb::Kb;

use crate::error;

const DEFAULT_MATCHES: u32 = 50;
const MAX_MATCHES: u32 = 500;
const MAX_CONTEXT: u32 = 10;
const MAX_PATTERN: usize = 1000;
/// Longer lines are cut, with `…` appended.
const MAX_LINE_CHARS: usize = 500;
/// The returned text, context included, stops near this many bytes.
const MAX_OUTPUT_BYTES: usize = 128 * 1024;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Rust regex syntax, matched against each line. `(?i)` makes it
    /// case-insensitive.
    pub pattern: String,
    /// Vault-relative globs, any of which a file must match (`*` stays within
    /// one path segment, `**` crosses them). Default: every markdown file.
    #[serde(default)]
    pub paths: Vec<String>,
    /// Lines of context before and after each match (default 0, max 10).
    #[serde(default)]
    pub context: Option<u32>,
    /// Stop after this many matching lines (default 50, max 500).
    #[serde(default)]
    pub max_matches: Option<u32>,
}

#[derive(Debug, Serialize)]
struct Match {
    path: String,
    /// 1-based.
    line: usize,
    text: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    before: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    after: Vec<String>,
}

#[derive(Debug, Serialize)]
struct GrepResult {
    matches: Vec<Match>,
    /// The output stopped early: more lines matched than `max_matches`, or
    /// the text reached the size cap. Long lines are cut either way.
    truncated: bool,
}

pub async fn run(kb: &Kb, args: Args) -> Result<CallToolResult, ErrorData> {
    if args.pattern.is_empty() || args.pattern.len() > MAX_PATTERN {
        return Err(error::invalid_args(
            "pattern",
            &format!("must be 1 to {MAX_PATTERN} bytes"),
        ));
    }
    let re = RegexBuilder::new(&args.pattern)
        .size_limit(1 << 20)
        .build()
        .map_err(|e| error::invalid_args("pattern", &e.to_string()))?;
    let context = args.context.unwrap_or(0).min(MAX_CONTEXT) as usize;
    let max = args
        .max_matches
        .unwrap_or(DEFAULT_MATCHES)
        .clamp(1, MAX_MATCHES) as usize;
    let s = kb.snapshot();
    let filter = Filter {
        path: args.paths,
        ..Filter::default()
    };
    let rows = s
        .index
        .query(&filter, None, None)
        .map_err(|e| error::invalid_args("paths", &e.to_string()))?;

    let mut matches = Vec::new();
    let mut truncated = false;
    let mut bytes = 0;
    'files: for row in rows {
        let Some(doc) = s.doc(&row.path) else {
            continue;
        };
        let lines: Vec<&str> = doc.raw.lines().collect();
        for (i, line) in lines.iter().enumerate() {
            if !re.is_match(line) {
                continue;
            }
            if matches.len() == max || bytes >= MAX_OUTPUT_BYTES {
                truncated = true;
                break 'files;
            }
            let own = |r: &[&str]| -> Vec<String> { r.iter().map(|l| cut(l)).collect() };
            let m = Match {
                path: doc.path.clone(),
                line: i + 1,
                text: cut(line),
                before: own(&lines[i.saturating_sub(context)..i]),
                after: own(&lines[i + 1..(i + 1 + context).min(lines.len())]),
            };
            bytes += m.text.len()
                + m.before
                    .iter()
                    .chain(&m.after)
                    .map(String::len)
                    .sum::<usize>();
            matches.push(m);
        }
    }
    let value =
        serde_json::to_value(&GrepResult { matches, truncated }).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}

/// `line` cut to `MAX_LINE_CHARS` characters.
fn cut(line: &str) -> String {
    match line.char_indices().nth(MAX_LINE_CHARS) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_lines_are_cut_on_a_char_boundary() {
        assert_eq!(cut("short"), "short");
        let long = "é".repeat(MAX_LINE_CHARS + 10);
        let out = cut(&long);
        assert_eq!(out.chars().count(), MAX_LINE_CHARS + 1);
        assert!(out.ends_with('…'));
    }
}
