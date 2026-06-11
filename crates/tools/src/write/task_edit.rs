//! Shared helpers for editing obsidian-tasks lines.

use kbmcp_domain::tasks::{Priority, TaskLine, parse_line};

/// All optional emoji metadata the writer knows how to add. Mirrors the
/// patch shape in `tasks_update`.
#[derive(Debug, Default, Clone)]
pub struct TaskPatch {
    pub text: Option<String>,
    pub due: Option<Option<String>>,
    pub scheduled: Option<Option<String>>,
    pub start: Option<Option<String>>,
    pub priority: Option<Option<Priority>>,
    pub recurrence: Option<Option<String>>,
    pub tags: Option<Vec<String>>,
}

/// Rebuild a task line from the parsed `TaskLine` plus the user-supplied
/// patch. Only fields known to the parser (text, due, scheduled, start,
/// priority, recurrence, tags, id_marker, done_date) are preserved; any
/// unrecognized tokens in the original raw line are dropped.
pub fn rewrite_line(original: &TaskLine, patch: &TaskPatch) -> String {
    let indent = leading_indent(&original.raw);
    let marker = checkbox_marker(original);

    let text = patch.text.clone().unwrap_or_else(|| original.text.clone());

    let due = patch.due.clone().unwrap_or_else(|| original.due.clone());
    let scheduled = patch
        .scheduled
        .clone()
        .unwrap_or_else(|| original.scheduled.clone());
    let start = patch
        .start
        .clone()
        .unwrap_or_else(|| original.start.clone());
    let priority = patch.priority.unwrap_or(original.priority);
    let recurrence = patch
        .recurrence
        .clone()
        .unwrap_or_else(|| original.recurrence.clone());
    let tags = patch.tags.clone().unwrap_or_else(|| original.tags.clone());

    let mut parts: Vec<String> = vec![format!("{indent}- [{marker}] {text}")];
    if let Some(p) = priority {
        parts.push(priority_emoji(p).to_owned());
    }
    if let Some(d) = &start {
        parts.push(format!("🛫 {d}"));
    }
    if let Some(d) = &scheduled {
        parts.push(format!("⏳ {d}"));
    }
    if let Some(d) = &due {
        parts.push(format!("📅 {d}"));
    }
    if let Some(r) = &recurrence {
        parts.push(format!("🔁 {r}"));
    }
    for tag in &tags {
        parts.push(format!("#{tag}"));
    }
    if let Some(id) = &original.id_marker {
        parts.push(format!("🆔 {id}"));
    }
    if let Some(d) = &original.done_date {
        parts.push(format!("✅ {d}"));
    }
    parts.join(" ")
}

/// Build a brand-new task line from scratch given the constituent pieces and
/// always-fresh `id_marker`.
#[allow(clippy::too_many_arguments)]
pub fn new_line(
    text: &str,
    due: Option<&str>,
    scheduled: Option<&str>,
    start: Option<&str>,
    priority: Option<Priority>,
    recurrence: Option<&str>,
    tags: &[String],
    id_marker: &str,
) -> String {
    let mut parts = vec![format!("- [ ] {text}")];
    if let Some(p) = priority {
        parts.push(priority_emoji(p).to_owned());
    }
    if let Some(d) = start {
        parts.push(format!("🛫 {d}"));
    }
    if let Some(d) = scheduled {
        parts.push(format!("⏳ {d}"));
    }
    if let Some(d) = due {
        parts.push(format!("📅 {d}"));
    }
    if let Some(r) = recurrence {
        parts.push(format!("🔁 {r}"));
    }
    for tag in tags {
        parts.push(format!("#{tag}"));
    }
    parts.push(format!("🆔 {id_marker}"));
    parts.join(" ")
}

fn leading_indent(raw: &str) -> &str {
    let end = raw
        .char_indices()
        .find(|(_, c)| !c.is_whitespace())
        .map(|(i, _)| i)
        .unwrap_or(raw.len());
    &raw[..end]
}

fn checkbox_marker(t: &TaskLine) -> &'static str {
    if t.done {
        "x"
    } else if t.in_progress {
        "/"
    } else if t.cancelled {
        "-"
    } else {
        " "
    }
}

fn priority_emoji(p: Priority) -> &'static str {
    match p {
        Priority::Highest => "🔺",
        Priority::High => "⏫",
        Priority::Medium => "🔼",
        Priority::Low => "🔽",
        Priority::Lowest => "⏬",
    }
}

/// Find the 1-based line number of the task whose `🆔 <marker>` matches.
pub fn find_line_by_marker(content: &str, marker: &str) -> Option<(usize, TaskLine)> {
    for (i, line) in content.lines().enumerate() {
        if let Some(parsed) = parse_line(line) {
            if parsed.id_marker.as_deref() == Some(marker) {
                return Some((i + 1, parsed));
            }
        }
    }
    None
}

/// Replace the 1-based `line_no` line in `content` with `replacement`.
/// Preserves trailing newline shape.
pub fn replace_line(content: &str, line_no: usize, replacement: &str) -> String {
    let trailing_newline = content.ends_with('\n');
    let mut lines: Vec<String> = content.lines().map(str::to_owned).collect();
    if line_no >= 1 && line_no <= lines.len() {
        lines[line_no - 1] = replacement.to_owned();
    }
    let mut out = lines.join("\n");
    if trailing_newline {
        out.push('\n');
    }
    out
}

/// Remove the 1-based `line_no` line from `content`. Preserves trailing
/// newline shape. Out-of-range `line_no` returns the content unchanged.
pub fn remove_line(content: &str, line_no: usize) -> String {
    let trailing_newline = content.ends_with('\n');
    let mut lines: Vec<String> = content.lines().map(str::to_owned).collect();
    if line_no >= 1 && line_no <= lines.len() {
        lines.remove(line_no - 1);
    }
    let mut out = lines.join("\n");
    if trailing_newline && !out.is_empty() {
        out.push('\n');
    }
    out
}

/// Insert a task line under a `## Tasks` heading. If the heading does not
/// exist, append both heading and task to the end of the file. Returns the
/// new content.
pub fn insert_under_tasks_heading(content: &str, task_line: &str) -> String {
    let trailing_newline = content.ends_with('\n');
    let mut lines: Vec<String> = content.lines().map(str::to_owned).collect();

    let heading_idx = lines
        .iter()
        .position(|l| l.trim_start().starts_with("## Tasks"));
    match heading_idx {
        Some(idx) => {
            // Find the end of this section (next `## ` or EOF).
            let next = lines[idx + 1..]
                .iter()
                .position(|l| l.trim_start().starts_with("## "))
                .map(|p| idx + 1 + p)
                .unwrap_or(lines.len());
            // Insert at end of section, trimming trailing blank lines.
            let mut insert_at = next;
            while insert_at > idx + 1
                && lines.get(insert_at - 1).map(|s| s.trim().is_empty()) == Some(true)
            {
                insert_at -= 1;
            }
            lines.insert(insert_at, task_line.to_owned());
        }
        None => {
            if !lines.is_empty() && !lines.last().is_some_and(|l| l.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push("## Tasks".to_owned());
            lines.push(String::new());
            lines.push(task_line.to_owned());
        }
    }
    let mut out = lines.join("\n");
    if trailing_newline {
        out.push('\n');
    }
    out
}

/// Mark a task line as completed in obsidian-tasks form: flip `[ ]` →
/// `[x]` and append `✅ <date>`. If already done, returns the original.
pub fn complete_line(original: &TaskLine, done_date: &str) -> String {
    if original.done {
        return original.raw.clone();
    }
    let indent = leading_indent(&original.raw);
    // Replace the checkbox in the raw line.
    let raw = &original.raw;
    let after_indent = &raw[indent.len()..];
    // The parser regex enforces `- [<m>] ` shape; safe to splice.
    let bytes = after_indent.as_bytes();
    let mut completed_body = String::new();
    if bytes.len() >= 5 && bytes[0] == b'-' && bytes[1] == b' ' && bytes[2] == b'[' {
        completed_body.push_str("- [x]");
        completed_body.push_str(&after_indent[5..]);
    } else {
        return original.raw.clone();
    }
    let mut line = format!("{indent}{completed_body}");
    line.push(' ');
    line.push_str("✅ ");
    line.push_str(done_date);
    line
}

/// Compute the next-occurrence date for a recurrence rule and a reference
/// date (the date on which the task was completed, in `YYYY-MM-DD` form).
///
/// Supports a small grammar (extensible later):
/// - `every day` / `every N days`
/// - `every week` / `every N weeks`
/// - `every month` / `every N months`
/// - `every year` / `every N years`
///
/// Returns `None` for unsupported rules.
pub fn next_occurrence(rule: &str, base: &str) -> Option<String> {
    let date = jiff::civil::Date::strptime("%Y-%m-%d", base).ok()?;
    let lower = rule.trim().to_ascii_lowercase();
    let rest = lower.strip_prefix("every")?.trim();
    let parts: Vec<&str> = rest.split_whitespace().collect();
    let (n, unit) = match parts.as_slice() {
        [unit] => (1i64, *unit),
        [n, unit] => (n.parse::<i64>().ok().filter(|&n| n > 0)?, *unit),
        _ => return None,
    };
    let next = match unit.trim_end_matches('s') {
        "day" => date.checked_add(jiff::Span::new().days(n)).ok()?,
        "week" => date.checked_add(jiff::Span::new().weeks(n)).ok()?,
        "month" => date.checked_add(jiff::Span::new().months(n)).ok()?,
        "year" => date.checked_add(jiff::Span::new().years(n)).ok()?,
        _ => return None,
    };
    Some(next.strftime("%Y-%m-%d").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_occurrence_basics() {
        assert_eq!(
            next_occurrence("every day", "2026-05-19").as_deref(),
            Some("2026-05-20")
        );
        assert_eq!(
            next_occurrence("every 2 weeks", "2026-05-19").as_deref(),
            Some("2026-06-02")
        );
        assert_eq!(
            next_occurrence("every month", "2026-01-31").as_deref(),
            Some("2026-02-28")
        );
    }

    #[test]
    fn next_occurrence_unsupported() {
        assert!(next_occurrence("every monday", "2026-05-19").is_none());
    }

    #[test]
    fn remove_line_drops_target_and_keeps_shape() {
        let body = "# Title\n\n- [ ] one 🆔 aaa\n- [ ] two 🆔 bbb\n";
        let out = remove_line(body, 3);
        assert!(!out.contains("🆔 aaa"));
        assert!(out.contains("🆔 bbb"));
        assert!(out.ends_with('\n'));
    }

    #[test]
    fn remove_line_out_of_range_is_noop() {
        let body = "a\nb\n";
        assert_eq!(remove_line(body, 99), body);
    }

    #[test]
    fn insert_under_existing_heading() {
        let body = "# Title\n\n## Tasks\n\n- [ ] one\n\n## Notes\n\nstuff\n";
        let out = insert_under_tasks_heading(body, "- [ ] two");
        assert!(out.contains("- [ ] one\n- [ ] two\n\n## Notes"));
    }

    #[test]
    fn insert_appends_section_when_missing() {
        let body = "# Title\n\nNo tasks heading here.\n";
        let out = insert_under_tasks_heading(body, "- [ ] new");
        assert!(out.contains("## Tasks\n\n- [ ] new"));
    }
}
