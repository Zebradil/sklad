//! Per-kind structured projections derived from the markdown body.
//!
//! These are best-effort extractions intended to help LLM clients reason about
//! the entity without reparsing markdown. The unstructured `body` field is
//! still always returned so downstream tooling can fall back to it.

use serde::Serialize;
use serde_json::{Value, json};

#[derive(Debug, Serialize)]
struct Note {
    ts: Option<String>,
    text: String,
}

#[derive(Debug, Serialize)]
struct TaskRef {
    text: String,
    done: bool,
}

#[derive(Debug, Serialize)]
struct JournalSection {
    heading: String,
    body: String,
}

pub fn for_kind(kind: &str, body: &str) -> Option<Value> {
    match kind {
        "project" | "project_dir" => Some(project(body)),
        "journal" => Some(journal(body)),
        _ => None,
    }
}

fn project(body: &str) -> Value {
    let sections = sections(body);
    let goal = sections
        .iter()
        .find(|(h, _)| h.eq_ignore_ascii_case("Goal") || h.eq_ignore_ascii_case("Goals"))
        .map(|(_, b)| b.trim().to_owned());

    let tasks: Vec<TaskRef> = sections
        .iter()
        .find(|(h, _)| h.eq_ignore_ascii_case("Tasks"))
        .map(|(_, b)| extract_tasks(b))
        .unwrap_or_default();

    let notes: Vec<Note> = sections
        .iter()
        .find(|(h, _)| h.eq_ignore_ascii_case("Notes"))
        .map(|(_, b)| extract_notes(b))
        .unwrap_or_default();

    json!({
        "goal": goal,
        "tasks": tasks,
        "notes": notes,
    })
}

fn journal(body: &str) -> Value {
    let date = body
        .lines()
        .find_map(|l| l.strip_prefix("# ").map(|s| s.trim().to_owned()));

    let sections: Vec<JournalSection> = sections(body)
        .into_iter()
        .map(|(heading, body)| JournalSection {
            heading,
            body: body.trim().to_owned(),
        })
        .collect();

    json!({
        "date": date,
        "sections": sections,
    })
}

/// Split a markdown body into (heading, content) pairs. Only `##`-level
/// sections are returned; anything before the first `##` is dropped (the
/// `# Title` line typically belongs to the entity itself).
fn sections(body: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut current: Option<(String, String)> = None;
    for line in body.lines() {
        if let Some(rest) = line.strip_prefix("## ") {
            if let Some(s) = current.take() {
                out.push(s);
            }
            current = Some((rest.trim().to_owned(), String::new()));
        } else if let Some((_, buf)) = current.as_mut() {
            buf.push_str(line);
            buf.push('\n');
        }
    }
    if let Some(s) = current {
        out.push(s);
    }
    out
}

fn extract_tasks(section_body: &str) -> Vec<TaskRef> {
    section_body
        .lines()
        .filter_map(kbmcp_domain::tasks::parse_line)
        .map(|t| TaskRef {
            text: t.text,
            done: t.done,
        })
        .collect()
}

fn extract_notes(section_body: &str) -> Vec<Note> {
    // Treat each non-empty paragraph as a note; if a leading "- " bullet, drop it.
    let mut notes = Vec::new();
    let mut buf = String::new();
    for line in section_body.lines() {
        if line.trim().is_empty() {
            if !buf.trim().is_empty() {
                notes.push(Note {
                    ts: None,
                    text: buf.trim().to_owned(),
                });
                buf.clear();
            }
        } else {
            if !buf.is_empty() {
                buf.push('\n');
            }
            buf.push_str(line.strip_prefix("- ").unwrap_or(line));
        }
    }
    if !buf.trim().is_empty() {
        notes.push(Note {
            ts: None,
            text: buf.trim().to_owned(),
        });
    }
    notes
}
