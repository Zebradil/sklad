//! `kb_read` — a file, or one section of it, with the `blob_sha` that
//! `kb_edit` takes as `expected_sha`.

use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sklad_core::Document;
use sklad_storage::fs::Root;
use sklad_storage::kb::Kb;

use crate::error;

/// Content past this many bytes comes in further calls, via `from_line`.
const MAX_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Vault-relative file path, e.g. `projects/foo.md`.
    pub path: String,
    /// One section instead of the whole file, subsections included: an
    /// anchor (`#next-action`) or a heading trail (`Goal > Details`, or just
    /// `Details` when that is unique).
    #[serde(default)]
    pub section: Option<String>,
    /// Start at this line of the file (1-based) instead of the beginning of
    /// the file or section: pass `next_line` from a truncated read.
    #[serde(default)]
    pub from_line: Option<usize>,
}

#[derive(Debug, Serialize)]
struct ReadResult {
    path: String,
    /// Of the whole file, whichever part is returned.
    blob_sha: String,
    content: String,
    /// First and last line of `content`, 1-based, inclusive.
    lines: (usize, usize),
    #[serde(skip_serializing_if = "Option::is_none")]
    heading: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    anchor: Option<String>,
    /// Set when `content` stops at the size cap: the line to continue from.
    #[serde(skip_serializing_if = "Option::is_none")]
    next_line: Option<usize>,
}

pub async fn run(kb: &Kb, root: &Root, args: Args) -> Result<CallToolResult, ErrorData> {
    let path = super::walked(&kb.snapshot(), &args.path)?;
    let (raw, blob_sha) = super::read_file(root, &path)?;
    let (range, first_line, heading, anchor) = match args.section.as_deref().map(str::trim) {
        None | Some("") => (0..raw.len(), 1, None, None),
        Some(spec) => {
            let doc = Document::parse(&path, raw.as_bytes()).map_err(error::internal)?;
            let i = find_section(&doc, spec).map_err(|m| error::invalid_args("section", &m))?;
            let s = &doc.sections[i];
            let last = doc.sections[i + 1..]
                .iter()
                .take_while(|t| t.level > s.level)
                .last()
                .unwrap_or(s);
            (
                s.bytes.start..last.bytes.end,
                s.line_start,
                Some(s.trail.clone()),
                s.anchor.clone(),
            )
        }
    };
    // Before the file or section starts means its start.
    let from = args.from_line.unwrap_or(first_line).max(first_line);
    let (content, lines, next_line) = window(&raw[range], first_line, from, MAX_BYTES)
        .ok_or_else(|| error::invalid_args("from_line", "outside the file or section"))?;
    let result = ReadResult {
        path,
        blob_sha,
        content,
        lines,
        heading,
        anchor,
        next_line,
    };
    let value = serde_json::to_value(&result).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}

/// The lines of `text` (whose first line is file line `first`) from line
/// `from` on, up to `max` bytes; a single longer line is cut at a character
/// boundary. Returns the content, its line range, and the line to continue
/// from when it stopped early. `None` when `from` is outside `text`.
fn window(
    text: &str,
    first: usize,
    from: usize,
    max: usize,
) -> Option<(String, (usize, usize), Option<usize>)> {
    if text.is_empty() && from == first {
        return Some((String::new(), (first, first), None));
    }
    let mut out = String::new();
    let mut last = None;
    for (n, line) in (first..).zip(text.split_inclusive('\n')) {
        if n < from {
            continue;
        }
        if out.len() + line.len() > max {
            if out.is_empty() {
                let cut = (0..=max).rev().find(|i| line.is_char_boundary(*i))?;
                out.push_str(&line[..cut]);
                last = Some(n);
            }
            return last.map(|l| (out, (from, l), Some(l + 1)));
        }
        out.push_str(line);
        last = Some(n);
    }
    last.map(|l| (out, (from, l), None))
}

/// The index of the section `spec` names: `#anchor`, or a heading trail
/// matched from its end, case-insensitively.
fn find_section(doc: &Document, spec: &str) -> Result<usize, String> {
    if let Some(anchor) = spec.strip_prefix('#') {
        return doc
            .section_for_anchor(anchor)
            .ok_or_else(|| missing(doc, spec));
    }
    let parts: Vec<&str> = spec
        .split('>')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    let hits: Vec<usize> = doc
        .sections
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            s.trail.len() >= parts.len()
                && s.trail[s.trail.len() - parts.len()..]
                    .iter()
                    .zip(&parts)
                    .all(|(h, p)| h.trim().eq_ignore_ascii_case(p))
        })
        .map(|(i, _)| i)
        .collect();
    match hits.as_slice() {
        [i] => Ok(*i),
        [] => doc
            .section_for_anchor(spec)
            .ok_or_else(|| missing(doc, spec)),
        many => Err(format!(
            "`{spec}` matches {} sections ({}); pass the anchor",
            many.len(),
            anchors(doc, many.iter().copied())
        )),
    }
}

fn missing(doc: &Document, spec: &str) -> String {
    format!(
        "no section `{spec}`; the file has {}",
        anchors(doc, 0..doc.sections.len())
    )
}

fn anchors(doc: &Document, sections: impl Iterator<Item = usize>) -> String {
    let list: Vec<String> = sections
        .filter_map(|i| doc.sections[i].anchor.as_ref())
        .map(|a| format!("#{a}"))
        .collect();
    if list.is_empty() {
        "no headings".to_owned()
    } else {
        list.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_caps_bytes_and_says_where_to_continue() {
        let text = "aa\nbb\ncc\n";
        assert_eq!(
            window(text, 1, 1, 100),
            Some((text.to_owned(), (1, 3), None))
        );
        assert_eq!(
            window(text, 1, 1, 7),
            Some(("aa\nbb\n".to_owned(), (1, 2), Some(3)))
        );
        assert_eq!(
            window(text, 5, 7, 100),
            Some(("cc\n".to_owned(), (7, 7), None))
        );
        assert_eq!(window(text, 1, 9, 100), None);
        // A line longer than the cap is cut, and the next read moves on.
        assert_eq!(
            window("ééé\nx\n", 1, 1, 3),
            Some(("é".to_owned(), (1, 1), Some(2)))
        );
    }

    fn doc() -> Document {
        Document::parse(
            "a.md",
            b"# T\n\nintro\n\n## Goal\n\ng\n\n### Details\n\nd\n\n## Notes\n\n### Details\n\nn\n",
        )
        .unwrap()
    }

    #[test]
    fn finds_by_anchor_trail_and_heading() {
        let d = doc();
        assert_eq!(
            d.sections[find_section(&d, "#goal").unwrap()].trail,
            ["T", "Goal"]
        );
        let i = find_section(&d, "Notes > Details").unwrap();
        assert_eq!(d.sections[i].trail, ["T", "Notes", "Details"]);
        assert_eq!(
            find_section(&d, "goal").unwrap(),
            find_section(&d, "#goal").unwrap()
        );
        let err = find_section(&d, "Details").unwrap_err();
        assert!(err.contains("matches 2 sections"), "{err}");
        let err = find_section(&d, "Nope").unwrap_err();
        assert!(err.contains("#goal"), "{err}");
    }
}
