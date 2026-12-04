//! The generated conventions block for `AGENTS.md` and the MCP
//! instructions (plan 12 §5, decision O2).

use std::fmt::Write as _;
use std::ops::Range;

use sklad_core::Document;

use crate::Framework;
use crate::def::{Condition, KindDef};
use crate::field::{FieldDef, FieldType};

const BEGIN: &str =
    "<!-- kb:conventions:begin — generated from .kb/framework.toml; edit that file -->";
const BEGIN_PREFIX: &str = "<!-- kb:conventions:begin";
const END: &str = "<!-- kb:conventions:end -->";

// ADR 0001 §8: the MCP tool names the conventions mention, in one place.
// They must match the tools `crates/tools` registers (ADR 0003).
const MCP_NEXT: &str = "kb_next";
const MCP_NEW: &str = "kb_create";
const MCP_SEARCH: &str = "kb_search";
const MCP_READ: &str = "kb_read";

/// Who reads the conventions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Audience {
    /// The local agent, through the `AGENTS.md` block: `sklad` commands.
    Agents,
    /// A remote agent, through the MCP server instructions: MCP tools.
    Mcp,
}

/// The generated block's markers are not one begin line followed by one
/// end line, so the block cannot be replaced safely.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("conventions block markers: {message}")]
pub struct MarkerError {
    /// 1-based line of the offending marker.
    pub line: usize,
    pub message: String,
}

/// The byte range of the generated block, from the start of the begin
/// line to the end of the end marker (its line ending excluded). A marker
/// counts only as a whole line, surrounding whitespace aside.
pub(crate) fn find_block(text: &str) -> Result<Option<Range<usize>>, MarkerError> {
    let mut begins = Vec::new();
    let mut ends = Vec::new();
    let mut pos = 0;
    // The open code fence: its character and length.
    let mut fence: Option<(char, usize)> = None;
    for (i, line) in text.split_inclusive('\n').enumerate() {
        let content = line.trim_end_matches(['\n', '\r']);
        let marker = content.trim();
        let run = |c: char| marker.len() - marker.trim_start_matches(c).len();
        let ticks = marker.chars().next().filter(|c| matches!(c, '`' | '~'));
        if let Some(c) = ticks.filter(|c| run(*c) >= 3) {
            fence = match fence {
                None => Some((c, run(c))),
                Some((open, n))
                    if open == c && run(c) >= n && marker.trim_matches(c).is_empty() =>
                {
                    None
                }
                other => other,
            };
        } else if fence.is_none() && marker.starts_with(BEGIN_PREFIX) && marker.ends_with("-->") {
            begins.push((i + 1, pos));
        } else if fence.is_none() && marker == END {
            ends.push((i + 1, pos + content.len()));
        }
        pos += line.len();
    }
    let error = |line: usize, message: &str| {
        Err(MarkerError {
            line,
            message: message.to_owned(),
        })
    };
    match (begins.as_slice(), ends.as_slice()) {
        ([], []) => Ok(None),
        ([(_, start)], [(_, end)]) if start < end => Ok(Some(*start..*end)),
        ([_], [(line, _)]) => error(*line, "the end marker comes before the begin marker"),
        ([], [(line, _), ..]) => error(*line, "an end marker without a begin marker"),
        ([(line, _), ..], []) => error(*line, "a begin marker without an end marker"),
        ([_, (line, _), ..], _) | (_, [_, (line, _), ..]) => {
            error(*line, "more than one generated block")
        }
    }
}

/// `\r\n` when the text uses it, else `\n`.
pub(crate) fn line_ending(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

impl Framework {
    /// The structure, frontmatter, states, task syntax, commands and guides
    /// the definition implies, as markdown.
    pub fn conventions(&self, audience: Audience) -> String {
        let mut s = String::from(
            "## KB conventions\n\n### Structure\n\n| Kind | Path | What |\n|---|---|---|\n",
        );
        for k in &self.kinds {
            let _ = writeln!(
                s,
                "| `{}` ({}) | {} | {} |",
                k.name,
                k.label,
                paths(k).join(" or "),
                k.description.replace('|', "\\|")
            );
        }
        if let Some(a) = &self.archive {
            let _ = writeln!(
                s,
                "\nAn archived unit keeps its path under `{}` and must be in a done state.",
                a.prefix
            );
        }
        if !self.standalone.is_empty() {
            s.push_str(match audience {
                Audience::Agents => {
                    "\nStandalone templates (`sklad new <name> <title> --path <path>`):"
                }
                Audience::Mcp => "\nStandalone templates (`kb_create` with a `path`):",
            });
            for t in &self.standalone {
                let _ = write!(s, " `{}`", t.name);
                if let Some(d) = &t.description {
                    let _ = write!(s, " ({})", d.trim_end_matches('.'));
                }
            }
            s.push('\n');
        }

        s.push_str("\n### Frontmatter\n\n");
        for k in &self.kinds {
            let mut line = format!("- `{}`: {}", k.name, fields(&k.fields));
            if let Some(m) = k.members.as_ref().and_then(|m| m.fields.as_deref()) {
                let _ = write!(line, "; files inside a unit: {}", fields(m));
            }
            s.push_str(&line);
            s.push_str(".\n");
        }

        let stateful: Vec<&KindDef> = self
            .kinds
            .iter()
            .filter(|k| k.state.is_some() || !k.sections.is_empty())
            .collect();
        if !stateful.is_empty() {
            s.push_str("\n### States\n\n");
        }
        for k in stateful {
            let _ = write!(s, "- `{}`:", k.name);
            if let Some(st) = &k.state {
                let _ = write!(
                    s,
                    " `{}` active (by rank) {}; inactive {}; done {}.",
                    st.field,
                    ticks(&st.active),
                    ticks(&st.inactive),
                    ticks(&st.done)
                );
            }
            s.push_str(&sections(k));
            if let Some(next) = &k.next {
                let _ = write!(s, " `## {next}` holds the next step.");
            }
            s.push('\n');
        }

        if let Some(t) = &self.tasks {
            s.push_str("\n### Tasks\n\nCheckbox items in any document:");
            let mut seen = Vec::new();
            for (m, state) in &t.markers {
                if !seen.contains(&state) {
                    seen.push(state);
                    let _ = write!(s, " `- [{m}]` {state},");
                }
            }
            s.pop();
            s.push_str(". Metadata follows the text:");
            for f in &t.fields {
                if let Some(syn) = f.syntax.first() {
                    let value = match f.ty {
                        FieldType::Date => "YYYY-MM-DD".to_owned(),
                        FieldType::Enum => f.values.join("|"),
                        _ => "text".to_owned(),
                    };
                    let _ = write!(s, " `{}{value}{}`", syn.before, syn.after);
                }
            }
            s.push('.');
            if let Some(tag) = &t.tag {
                let _ = write!(s, " Tags match `{tag}`.");
            }
            s.push('\n');
        }

        s.push_str("\n### Commands\n\n");
        match audience {
            Audience::Agents => s.push_str(
                "- `sklad next`: active work items, then open tasks by date.\n\
                 - `sklad new <kind> <title>`: create a unit from its template at the right path.\n\
                 - `sklad check --changed`: validate changed files before committing.\n\
                 - `sklad search <query>`: find sections across the KB.\n",
            ),
            Audience::Mcp => {
                let _ = write!(
                    s,
                    "- `{MCP_NEXT}`: active work items, then open tasks by date.\n\
                     - `{MCP_NEW}`: create a unit from its template at the right path.\n\
                     - `{MCP_SEARCH}`: find sections across the KB.\n"
                );
            }
        }
        let guides: Vec<&KindDef> = self.kinds.iter().filter(|k| k.guide.is_some()).collect();
        if !guides.is_empty() {
            s.push_str("\n### Guides\n\n");
        }
        for k in guides {
            let guide = k.guide.as_deref().unwrap_or_default();
            let _ = match audience {
                Audience::Agents => {
                    writeln!(s, "- Before working on a `{}`, read `{guide}`.", k.name)
                }
                Audience::Mcp => writeln!(
                    s,
                    "- Before working on a `{}`, read `{guide}` with `{MCP_READ}`.",
                    k.name
                ),
            };
        }
        s
    }

    /// The block as it belongs in `AGENTS.md`, markers included, with
    /// `nl` line endings.
    pub(crate) fn conventions_block(&self, nl: &str) -> String {
        let block = format!("{BEGIN}\n{}{END}", self.conventions(Audience::Agents));
        block.replace('\n', nl)
    }

    /// `agents_md` with its generated block replaced by the current one, or
    /// with the block appended when it has none. Nothing else changes, and
    /// the file's line ending is kept. Fails, changing nothing, unless the
    /// markers are one begin line followed by one end line.
    pub fn fix_conventions_block(&self, agents_md: &str) -> Result<String, MarkerError> {
        let nl = line_ending(agents_md);
        let block = self.conventions_block(nl);
        Ok(match find_block(agents_md)? {
            Some(r) => format!("{}{block}{}", &agents_md[..r.start], &agents_md[r.end..]),
            None => {
                let sep = if agents_md.is_empty() || agents_md.ends_with(&nl.repeat(2)) {
                    String::new()
                } else if agents_md.ends_with(nl) {
                    nl.to_owned()
                } else {
                    nl.repeat(2)
                };
                format!("{agents_md}{sep}{block}{nl}")
            }
        })
    }

    /// `conventions(Audience::Mcp)` plus the `AGENTS.md` sections named in
    /// `[conventions] mcp_include`, each with its subsections.
    pub fn mcp_instructions(&self, agents: Option<&Document>) -> String {
        let mut out = self.conventions(Audience::Mcp);
        let (Some(conv), Some(doc)) = (&self.conventions, agents) else {
            return out;
        };
        for name in &conv.mcp_include {
            let Some(i) = doc
                .sections
                .iter()
                .position(|s| s.trail.last() == Some(name))
            else {
                continue;
            };
            let level = doc.sections[i].level;
            let start = doc.sections[i].bytes.start;
            let mut end = doc.sections[i + 1..]
                .iter()
                .take_while(|s| s.level > level)
                .last()
                .unwrap_or(&doc.sections[i])
                .bytes
                .end;
            // The generated block opens with a comment, not a heading, so it
            // can sit inside a hand-written section.
            if let Some(block) = find_block(&doc.raw)
                .ok()
                .flatten()
                .filter(|b| (start..end).contains(&b.start))
            {
                end = block.start;
            }
            out.push('\n');
            out.push_str(doc.raw[start..end].trim_end());
            out.push('\n');
        }
        out
    }
}

fn paths(k: &KindDef) -> Vec<String> {
    let mut out: Vec<String> = k.file.iter().map(|p| format!("`{}`", p.source())).collect();
    if let (Some(dir), Some(entry)) = (&k.dir, &k.entry) {
        out.push(format!("`{}/{entry}`", dir.source()));
    }
    out
}

/// Required sections: always present, non-empty as their condition says.
fn sections(k: &KindDef) -> String {
    if k.sections.is_empty() {
        return String::new();
    }
    let list: Vec<String> = k
        .sections
        .iter()
        .map(|(h, c)| {
            let when = match c {
                Condition::Always => "always",
                Condition::Active => "while active",
                Condition::Inactive => "while inactive",
                Condition::Done => "when done",
            };
            format!("`## {h}` (non-empty {when})")
        })
        .collect();
    format!(
        " Required sections, always present even when empty: {}.",
        list.join(", ")
    )
}

fn ticks(values: &[String]) -> String {
    if values.is_empty() {
        return "none".to_owned();
    }
    values
        .iter()
        .map(|v| format!("`{v}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn fields(fields: &[FieldDef]) -> String {
    if fields.is_empty() {
        return "no fields".to_owned();
    }
    fields
        .iter()
        .map(|f| {
            let ty = match f.ty {
                FieldType::Enum => f
                    .values
                    .iter()
                    .map(|v| format!("`{v}`"))
                    .collect::<Vec<_>>()
                    .join("/"),
                FieldType::Ref => format!("{} id", f.kind.as_deref().unwrap_or("unit")),
                FieldType::Text => match &f.pattern {
                    Some(p) => format!("text `{p}`"),
                    None => "text".to_owned(),
                },
                other => other.as_str().to_owned(),
            };
            let required = if f.required { ", required" } else { "" };
            format!("`{}` ({ty}{required})", f.name)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn fw() -> Framework {
        let def = r#"
version = 1
[conventions]
agents_file = "AGENTS.md"
mcp_include = ["Editing Rules"]
[kinds.ticket]
label = "Tickets"
description = "Bounded work."
dir = "tickets/{slug}"
entry = "TICKET.md"
guide = "tickets/AGENTS.md"
next = { summary = "Next action" }
[kinds.ticket.fields]
state = { type = "enum", values = ["ready", "done"], required = true }
[kinds.ticket.state]
field = "state"
active = ["ready"]
done = ["done"]
[kinds.ticket.sections]
"Next action" = "active"
[tasks]
markers = { " " = "open", "x" = "done", "X" = "done" }
open = ["open"]
[tasks.fields]
due = { type = "date", syntax = ["@due({})"] }
"#;
        Framework::from_source(def, BTreeMap::new()).unwrap()
    }

    #[test]
    fn renders_structure_states_tasks_and_guides() {
        let text = fw().conventions(Audience::Agents);
        for want in [
            "| `ticket` (Tickets) | `tickets/{slug}/TICKET.md` | Bounded work. |",
            "- `ticket`: `state` (`ready`/`done`, required).",
            "- `ticket`: `state` active (by rank) `ready`; inactive none; done `done`. Required sections, always present even when empty: `## Next action` (non-empty while active). `## Next action` holds the next step.",
            "Checkbox items in any document: `- [ ]` open, `- [x]` done. Metadata follows the text: `@due(YYYY-MM-DD)`.",
            "- `sklad next`",
            "- Before working on a `ticket`, read `tickets/AGENTS.md`.",
        ] {
            assert!(text.contains(want), "missing {want:?} in\n{text}");
        }
        let mcp = fw().conventions(Audience::Mcp);
        assert!(mcp.contains("`kb_next`") && mcp.contains("`kb_create`"));
        assert!(!mcp.contains("sklad check") && !mcp.contains("sklad new"));
        assert!(mcp.contains("with `kb_read`"));
    }

    #[test]
    fn fix_replaces_only_the_block() {
        let fw = fw();
        let stale = format!("# Rules\n\nKeep this.\n\n  {BEGIN}\nold\n{END}  \n\n## After\n");
        let fixed = fw.fix_conventions_block(&stale).unwrap();
        assert!(fixed.starts_with(&format!(
            "# Rules\n\nKeep this.\n\n{BEGIN}\n## KB conventions"
        )));
        assert!(fixed.ends_with(&format!("{END}\n\n## After\n")));
        assert!(!fixed.contains("\nold\n"));
        assert_eq!(fw.fix_conventions_block(&fixed).unwrap(), fixed);
    }

    #[test]
    fn markers_count_only_as_whole_lines() {
        let fw = fw();
        let prose = format!("Mention {BEGIN} inline and {END} too.\n");
        assert_eq!(find_block(&prose), Ok(None));
        let fixed = fw.fix_conventions_block(&prose).unwrap();
        assert!(fixed.starts_with(&prose), "hand-written text is kept");
        for (text, line, what) in [
            (
                format!("{BEGIN}\n{END}\n{BEGIN}\n{END}\n"),
                3,
                "more than one",
            ),
            (format!("{END}\n{BEGIN}\n"), 1, "end marker comes before"),
            (format!("x\n{BEGIN}\n"), 2, "without an end"),
            (format!("{END}\n"), 1, "without a begin"),
        ] {
            let err = fw.fix_conventions_block(&text).unwrap_err();
            assert_eq!(err.line, line, "{text:?}");
            assert!(err.message.contains(what), "{err}");
        }
    }

    #[test]
    fn markers_in_code_fences_are_text() {
        let fw = fw();
        let doc = format!(
            "# Rules\n\n```markdown\n{BEGIN}\n~~~~\n{END}\n```\n\n~~~\n{END}\n~~~\n\n{BEGIN}\nold\n{END}\n"
        );
        let range = find_block(&doc).unwrap().unwrap();
        assert_eq!(&doc[range.clone()], format!("{BEGIN}\nold\n{END}"));
        let fixed = fw.fix_conventions_block(&doc).unwrap();
        assert!(fixed.starts_with(&doc[..range.start]));
    }

    #[test]
    fn keeps_line_endings_and_trailing_whitespace() {
        let fw = fw();
        let crlf = format!("# Rules\r\n\r\n{BEGIN}\r\nold\r\n{END}\r\n");
        let fixed = fw.fix_conventions_block(&crlf).unwrap();
        assert!(!fixed.replace("\r\n", "").contains('\n'), "{fixed:?}");
        let doc = Document::parse("AGENTS.md", fixed.as_bytes()).unwrap();
        let mut out = Vec::new();
        fw.check_conventions(&doc, &mut crate::check::Out::new("AGENTS.md", &mut out));
        assert!(out.is_empty(), "{out:?}");

        assert_eq!(
            fw.fix_conventions_block("# Rules\n").unwrap(),
            format!("# Rules\n\n{}\n", fw.conventions_block("\n"))
        );
        assert_eq!(
            fw.fix_conventions_block("# Rules\n\n\n").unwrap(),
            format!("# Rules\n\n\n{}\n", fw.conventions_block("\n"))
        );
        assert_eq!(
            fw.fix_conventions_block("# Rules  ").unwrap(),
            format!("# Rules  \n\n{}\n", fw.conventions_block("\n"))
        );
    }

    #[test]
    fn mcp_instructions_include_named_sections() {
        let doc = Document::parse(
            "AGENTS.md",
            b"# A\n\n## Editing Rules\n\nBe careful.\n\n### Sub\n\nMore.\n\n## Git\n\nPush.\n",
        )
        .unwrap();
        let text = fw().mcp_instructions(Some(&doc));
        assert!(
            text.ends_with("## Editing Rules\n\nBe careful.\n\n### Sub\n\nMore.\n"),
            "{text}"
        );
        assert!(!text.contains("Push."));
    }
}
