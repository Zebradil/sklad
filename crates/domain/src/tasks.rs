use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Priority {
    Highest = 0,
    High = 1,
    Medium = 2,
    Low = 3,
    Lowest = 4,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TaskLine {
    pub file_path: String,
    pub line_no: usize,
    pub text: String,
    pub done: bool,
    pub in_progress: bool,
    pub cancelled: bool,
    pub due: Option<String>,
    pub scheduled: Option<String>,
    pub start: Option<String>,
    pub done_date: Option<String>,
    pub priority: Option<Priority>,
    pub recurrence: Option<String>,
    pub id_marker: Option<String>,
    pub tags: Vec<String>,
    pub raw: String,
}

static TASK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*- \[([ x/X-])\] (.*)$").unwrap());

static DUE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"📅\s*(\d{4}-\d{2}-\d{2})").unwrap());

static SCHEDULED_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"⏳\s*(\d{4}-\d{2}-\d{2})").unwrap());

static START_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"🛫\s*(\d{4}-\d{2}-\d{2})").unwrap());

static DONE_DATE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"✅\s*(\d{4}-\d{2}-\d{2})").unwrap());

static RECURRENCE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"🔁\s*([^\s📅⏳🛫✅🔺⏫🔼🔽⏬🆔#]+(?:\s+[^\s📅⏳🛫✅🔺⏫🔼🔽⏬🆔#]+)*)").unwrap()
});

static ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"🆔\s*(\S+)").unwrap());

static TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[\s()\[\],;!?])#([a-zA-Z][\w/-]*)").unwrap());

pub fn extract_tags(s: &str) -> Vec<String> {
    TAG_RE.captures_iter(s).map(|c| c[1].to_owned()).collect()
}

pub fn parse_line(s: &str) -> Option<TaskLine> {
    let caps = TASK_RE.captures(s)?;
    let marker = caps.get(1)?.as_str();
    let content = caps.get(2)?.as_str();

    let done = marker == "x" || marker == "X";
    let in_progress = marker == "/";
    let cancelled = marker == "-";

    let priority = if content.contains('🔺') {
        Some(Priority::Highest)
    } else if content.contains('⏫') {
        Some(Priority::High)
    } else if content.contains('🔼') {
        Some(Priority::Medium)
    } else if content.contains('🔽') {
        Some(Priority::Low)
    } else if content.contains('⏬') {
        Some(Priority::Lowest)
    } else {
        None
    };

    let due = DUE_RE.captures(content).map(|c| c[1].to_owned());
    let scheduled = SCHEDULED_RE.captures(content).map(|c| c[1].to_owned());
    let start = START_RE.captures(content).map(|c| c[1].to_owned());
    let done_date = DONE_DATE_RE.captures(content).map(|c| c[1].to_owned());
    let recurrence = RECURRENCE_RE
        .captures(content)
        .map(|c| c[1].trim().to_owned());
    let id_marker = ID_RE.captures(content).map(|c| c[1].to_owned());

    let tags: Vec<String> = TAG_RE
        .captures_iter(content)
        .map(|c| c[1].to_owned())
        .collect();

    let text = normalize_text(content);

    Some(TaskLine {
        file_path: String::new(),
        line_no: 0,
        text,
        done,
        in_progress,
        cancelled,
        due,
        scheduled,
        start,
        done_date,
        priority,
        recurrence,
        id_marker,
        tags,
        raw: s.to_owned(),
    })
}

fn normalize_text(content: &str) -> String {
    let mut text = content.to_owned();
    for re in [
        &*DUE_RE,
        &*SCHEDULED_RE,
        &*START_RE,
        &*DONE_DATE_RE,
        &*RECURRENCE_RE,
        &*ID_RE,
    ] {
        text = re.replace_all(&text, "").into_owned();
    }
    for emoji in ["🔺", "⏫", "🔼", "🔽", "⏬"] {
        text = text.replace(emoji, "");
    }
    // Collapse whitespace but preserve structure
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    text.trim().to_owned()
}

pub fn serialize(t: &TaskLine) -> String {
    // Prefer raw round-trip when available
    t.raw.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_simple_task() {
        let line = "- [ ] Buy groceries";
        let task = parse_line(line).unwrap();
        assert_eq!(task.text, "Buy groceries");
        assert!(!task.done);
        assert!(!task.in_progress);
        assert!(!task.cancelled);
    }

    #[test]
    fn parse_done_task() {
        let line = "- [x] Completed task ✅ 2026-05-14";
        let task = parse_line(line).unwrap();
        assert!(task.done);
        assert_eq!(task.done_date.as_deref(), Some("2026-05-14"));
    }

    #[test]
    fn parse_in_progress() {
        let line = "- [/] Working on this";
        let task = parse_line(line).unwrap();
        assert!(task.in_progress);
    }

    #[test]
    fn parse_cancelled() {
        let line = "- [-] Cancelled task";
        let task = parse_line(line).unwrap();
        assert!(task.cancelled);
    }

    #[test]
    fn parse_with_dates() {
        let line = "- [ ] Do thing 📅 2026-06-01 ⏳ 2026-05-20 🛫 2026-05-15";
        let task = parse_line(line).unwrap();
        assert_eq!(task.due.as_deref(), Some("2026-06-01"));
        assert_eq!(task.scheduled.as_deref(), Some("2026-05-20"));
        assert_eq!(task.start.as_deref(), Some("2026-05-15"));
        assert_eq!(task.text, "Do thing");
    }

    #[test]
    fn parse_priority() {
        assert_eq!(
            parse_line("- [ ] Highest 🔺").unwrap().priority,
            Some(Priority::Highest)
        );
        assert_eq!(
            parse_line("- [ ] High ⏫").unwrap().priority,
            Some(Priority::High)
        );
        assert_eq!(
            parse_line("- [ ] Medium 🔼").unwrap().priority,
            Some(Priority::Medium)
        );
        assert_eq!(
            parse_line("- [ ] Low 🔽").unwrap().priority,
            Some(Priority::Low)
        );
        assert_eq!(
            parse_line("- [ ] Lowest ⏬").unwrap().priority,
            Some(Priority::Lowest)
        );
    }

    #[test]
    fn parse_recurrence() {
        let line = "- [ ] Weekly review 🔁 every week";
        let task = parse_line(line).unwrap();
        assert_eq!(task.recurrence.as_deref(), Some("every week"));
    }

    #[test]
    fn parse_id_marker() {
        let line = "- [ ] Task with id 🆔 abc123";
        let task = parse_line(line).unwrap();
        assert_eq!(task.id_marker.as_deref(), Some("abc123"));
    }

    #[test]
    fn parse_tags() {
        let line = "- [ ] Tagged task #work #urgent";
        let task = parse_line(line).unwrap();
        assert_eq!(task.tags, vec!["work", "urgent"]);
    }

    #[test]
    fn tags_do_not_match_url_fragments() {
        let line = "- [ ] See https://example.com/page#section for details #real-tag";
        let task = parse_line(line).unwrap();
        assert_eq!(task.tags, vec!["real-tag"]);
    }

    #[test]
    fn extract_tags_excludes_url_fragments() {
        let s = "check https://example.com/page#section and #mytag";
        let tags = extract_tags(s);
        assert_eq!(tags, vec!["mytag"]);
    }

    #[test]
    fn non_task_line() {
        assert!(parse_line("Just a regular line").is_none());
        assert!(parse_line("- Not a task").is_none());
    }

    #[test]
    fn parse_indented_task() {
        let task = parse_line("  - [ ] Subtask").unwrap();
        assert_eq!(task.text, "Subtask");
        assert!(!task.done);

        let task = parse_line("\t- [x] Done subtask").unwrap();
        assert!(task.done);
    }

    #[test]
    fn round_trip_via_raw() {
        let line = "- [ ] Do thing 📅 2026-06-01 ⏳ 2026-05-20 🛫 2026-05-15 ⏫ #work 🆔 abc123";
        let task = parse_line(line).unwrap();
        assert_eq!(serialize(&task), line);
    }
}
