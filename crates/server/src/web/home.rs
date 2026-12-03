//! The owner home page: what is due, what is active, what changed lately.
//!
//! Everything here is a pure function of the indexed notes, their open tasks,
//! and "today", so it can be tested without a server or a clock.

use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use jiff::civil::Date;
use jiff::tz::TimeZone;
use maud::{Markup, PreEscaped, html};
use regex::Regex;
use sklad_core::VaultIndex;
use sklad_framework::{Framework, Role};

use super::nav::Entry;
use super::render::{render_inline, url_path_of};

/// Days ahead the "Next 7 days" list looks.
pub const UPCOMING_DAYS: i64 = 7;

/// An overdue group whose tasks are all older than this, none of them
/// recurring, is folded away: a plan that slipped, not today's work.
const STALE_DAYS: i64 = 30;

/// An active project untouched for longer than this is drawn quieter.
const QUIET_DAYS: i64 = 21;

const RECENT_LIMIT: usize = 8;

const ICON_REPEAT: PreEscaped<&str> = PreEscaped(
    r#"<svg aria-hidden="true" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12a9 9 0 0 1 15.5-6.3L21 8M21 3v5h-5M21 12a9 9 0 0 1-15.5 6.3L3 16M3 21v-5h5"/></svg>"#,
);
const ICON_CHEVRON: PreEscaped<&str> = PreEscaped(
    r#"<svg class="chev" aria-hidden="true" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m9 6 6 6-6 6"/></svg>"#,
);

/// A task in an open state, as the home page needs it.
pub struct OpenTask {
    pub file_path: String,
    pub line_no: usize,
    pub text: String,
    pub due: Option<Date>,
    pub recurrence: Option<String>,
    /// Rank of its priority, highest first; `usize::MAX` without one.
    pub priority: usize,
}

pub struct Home<'a> {
    pub fw: &'a Framework,
    pub entries: &'a [Entry],
    pub open: &'a [OpenTask],
    pub today: Date,
    pub tz: &'a TimeZone,
    pub links: &'a VaultIndex,
}

struct Dated<'a> {
    task: &'a OpenTask,
    due: Date,
}

impl Home<'_> {
    pub fn render(&self) -> Markup {
        let by_path: HashMap<&str, &Entry> =
            self.entries.iter().map(|e| (e.path.as_str(), e)).collect();
        let title = |path: &str| {
            by_path
                .get(path)
                .map_or(path, |e| e.title.as_str())
                .to_owned()
        };

        let dated: Vec<Dated> = self
            .open
            .iter()
            .filter_map(|task| {
                Some(Dated {
                    task,
                    due: task.due?,
                })
            })
            .collect();

        let mut upcoming: BTreeMap<Date, Vec<&Dated>> = BTreeMap::new();
        let mut overdue: Vec<&Dated> = Vec::new();
        for d in &dated {
            match days(d.due, self.today) {
                age if age > 0 => overdue.push(d),
                age if -age <= UPCOMING_DAYS => upcoming.entry(d.due).or_default().push(d),
                _ => {}
            }
        }
        let groups = self.overdue_groups(overdue);
        let projects = self.projects(&dated);
        let label = self.home_label();
        let upcoming_count: usize = upcoming.values().map(Vec::len).sum();
        let overdue_count: usize = groups.iter().map(|g| g.tasks.len()).sum();

        html! {
            header ."today" {
                time datetime=(self.today) { (self.today.strftime("%A · %-d %b %Y")) }
                h1 { "Today" }
                p {
                    (upcoming_count) " due in the next 7 days, "
                    span class=[(overdue_count > 0).then_some("warn")] { (overdue_count) " overdue" }
                    ", " (projects.len()) " active " (label) "."
                }
            }
            div ."columns" {
                div {
                    section aria-labelledby="h-next" {
                        h2 #h-next ."eyebrow" { "Next 7 days" }
                        @if upcoming.is_empty() {
                            p ."empty" { "Nothing due." }
                        }
                        @for (due, tasks) in &upcoming {
                            div ."day" {
                                div ."day-badge" {
                                    span { (due.strftime("%a")) }
                                    strong { (due.day()) }
                                }
                                ul {
                                    @for d in tasks {
                                        li {
                                            input type="checkbox" disabled aria-label="Open task";
                                            span {
                                                (self.task_text(d.task))
                                                span ."sub" {
                                                    time datetime=(due) { (until_label(days(self.today, *due))) }
                                                    " · "
                                                    a href=(url_path_of(&d.task.file_path)) { (title(&d.task.file_path)) }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    @if !groups.is_empty() {
                        section aria-labelledby="h-overdue" {
                            h2 #h-overdue ."eyebrow" { "Overdue" span ."count warn" { (overdue_count) } }
                            div ."box" {
                                @for group in &groups {
                                    @if group.stale {
                                        details {
                                            summary {
                                                (ICON_CHEVRON)
                                                span ."text" {
                                                    strong { (group.tasks.len()) " stale " (plural(group.tasks.len(), "task", "tasks")) }
                                                    span ."muted" { " in " }
                                                    a href=(url_path_of(group.path)) { (title(group.path)) }
                                                }
                                                span ."age" { (age_range(self.today, &group.tasks)) }
                                            }
                                            @for d in &group.tasks { (self.overdue_task(d)) }
                                        }
                                    } @else {
                                        div ."box-head" {
                                            a href=(url_path_of(group.path)) { (title(group.path)) }
                                            @if group.tasks.iter().all(|d| d.task.recurrence.is_some()) {
                                                span { "recurring" }
                                            }
                                        }
                                        @for d in &group.tasks { (self.overdue_task(d)) }
                                    }
                                }
                            }
                        }
                    }
                }
                div {
                    section aria-labelledby="h-projects" {
                        h2 #h-projects ."eyebrow" { "Active " (label) }
                        @if projects.is_empty() {
                            p ."empty" { "None." }
                        } @else {
                            ul ."projects" {
                                @for p in &projects {
                                    li class=[p.quiet.then_some("quiet")] {
                                        a href=(url_path_of(&p.entry.path)) {
                                            span ."trunc" {
                                                span ."title" { (p.entry.title) }
                                                span ."next" ."trunc" ."warn"[p.next_overdue] { (p.next) }
                                            }
                                            span ."open" { (p.open) " open" }
                                            time datetime=(p.updated) { (ago_label(days(p.updated, self.today))) }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    section aria-labelledby="h-recent" {
                        h2 #h-recent ."eyebrow" { "Recently changed" }
                        ul ."recent" {
                            @for (entry, date) in self.recent() {
                                li {
                                    time datetime=(date) { (ago_label(days(date, self.today))) }
                                    span ."trunc" {
                                        a href=(url_path_of(&entry.path)) { (entry.title) }
                                        " " span ."where" { (self.whereabouts(&entry.path, &title)) }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    fn task_text(&self, task: &OpenTask) -> Markup {
        PreEscaped(render_inline(&task.text, self.links, &task.file_path))
    }

    fn overdue_task(&self, d: &Dated) -> Markup {
        html! {
            div ."task" {
                @if let Some(every) = &d.task.recurrence {
                    (ICON_REPEAT)
                    span ."text" { (self.task_text(d.task)) " " span ."muted" { "· " (every) } }
                } @else {
                    input type="checkbox" disabled aria-label="Open task";
                    span ."text" { (self.task_text(d.task)) }
                }
                time ."age" datetime=(d.due) { (days(d.due, self.today)) " d" }
            }
        }
    }

    /// Overdue tasks grouped by file: live groups first, most recently due
    /// first; stale groups after them.
    fn overdue_groups<'a>(&self, overdue: Vec<&'a Dated<'a>>) -> Vec<Group<'a>> {
        let mut groups: Vec<Group> = Vec::new();
        for d in overdue {
            match groups.iter_mut().find(|g| g.path == d.task.file_path) {
                Some(group) => group.tasks.push(d),
                None => groups.push(Group {
                    path: &d.task.file_path,
                    tasks: vec![d],
                    stale: false,
                }),
            }
        }
        for group in &mut groups {
            group.tasks.sort_by_key(|d| (d.due, d.task.line_no));
            group.stale = group
                .tasks
                .iter()
                .all(|d| d.task.recurrence.is_none() && days(d.due, self.today) > STALE_DAYS);
        }
        groups.sort_by_key(|g| {
            let newest = g.tasks.iter().map(|d| d.due).max();
            (g.stale, std::cmp::Reverse(newest), g.path)
        });
        groups
    }

    fn projects(&self, dated: &[Dated]) -> Vec<Project<'_>> {
        let mut projects: Vec<Project> = self
            .entries
            .iter()
            .filter(|e| {
                e.active
                    && !e.archived
                    && self.fw.kind(&e.kind).is_some_and(|k| k.nav.home)
                    && self
                        .fw
                        .classify(&e.path)
                        .is_some_and(|c| c.role == Role::Entry)
            })
            .map(|entry| {
                // A directory unit owns every note inside it.
                let scope = |path: &str| self.fw.owner(path).is_some_and(|o| o.entry == entry.path);
                let open = self.open.iter().filter(|t| scope(&t.file_path)).count();
                let mtime = self
                    .entries
                    .iter()
                    .filter(|e| scope(&e.path))
                    .map(|e| e.mtime)
                    .max()
                    .unwrap_or(entry.mtime);
                let updated = date_of(mtime, self.tz).unwrap_or(self.today);

                let next_due = dated
                    .iter()
                    .filter(|d| scope(&d.task.file_path))
                    .min_by_key(|d| (d.due, d.task.line_no));
                let (next, next_overdue) = match next_due {
                    Some(d) if d.due < self.today => {
                        (format!("Overdue: {}", plain(&d.task.text)), true)
                    }
                    Some(d) => (
                        format!(
                            "Next: {} · {}",
                            plain(&d.task.text),
                            d.due.strftime("%a %-d %b")
                        ),
                        false,
                    ),
                    None => match self
                        .open
                        .iter()
                        .filter(|t| scope(&t.file_path))
                        .min_by_key(|t| (t.priority, t.file_path.as_str(), t.line_no))
                    {
                        Some(t) => (plain(&t.text), false),
                        None => ("No open tasks".to_owned(), false),
                    },
                };

                Project {
                    entry,
                    open,
                    updated,
                    quiet: days(updated, self.today) > QUIET_DAYS,
                    next,
                    next_overdue,
                }
            })
            .collect();
        projects.sort_by(|a, b| {
            b.updated
                .cmp(&a.updated)
                .then_with(|| a.entry.title.cmp(&b.entry.title))
        });
        projects
    }

    /// The most recently modified notes the sidebar would show.
    fn recent(&self) -> Vec<(&Entry, Date)> {
        let mut entries: Vec<&Entry> = self
            .entries
            .iter()
            .filter(|e| !e.kind.is_empty() && !e.archived)
            .collect();
        entries.sort_by(|a, b| b.mtime.cmp(&a.mtime).then_with(|| a.path.cmp(&b.path)));
        entries
            .into_iter()
            .take(RECENT_LIMIT)
            .filter_map(|e| Some((e, date_of(e.mtime, self.tz)?)))
            .collect()
    }

    /// Where a note lives, in words: the unit it belongs to, else its kind.
    fn whereabouts(&self, path: &str, title: &dyn Fn(&str) -> String) -> String {
        let Some(owner) = self.fw.owner(path) else {
            return String::new();
        };
        if owner.entry != path && self.entries.iter().any(|e| e.path == owner.entry) {
            return title(&owner.entry);
        }
        self.fw
            .kind(&owner.kind)
            .map_or_else(String::new, |k| k.label.clone())
    }

    /// The labels of the kinds the home page lists, lowercased.
    fn home_label(&self) -> String {
        self.fw
            .kinds()
            .iter()
            .filter(|k| k.nav.home)
            .map(|k| k.label.to_lowercase())
            .collect::<Vec<_>>()
            .join(" and ")
    }
}

struct Group<'a> {
    path: &'a str,
    tasks: Vec<&'a Dated<'a>>,
    stale: bool,
}

struct Project<'a> {
    entry: &'a Entry,
    open: usize,
    updated: Date,
    quiet: bool,
    next: String,
    next_overdue: bool,
}

/// Whole days from `from` to `to`; negative when `to` is earlier.
fn days(from: Date, to: Date) -> i64 {
    from.until(to).map_or(0, |span| i64::from(span.get_days()))
}

fn date_of(mtime: i64, tz: &TimeZone) -> Option<Date> {
    Some(
        jiff::Timestamp::from_second(mtime)
            .ok()?
            .to_zoned_datetime(tz.clone())
            .date(),
    )
}

fn ago_label(days: i64) -> String {
    match days {
        ..=0 => "today".to_owned(),
        1 => "yesterday".to_owned(),
        2..14 => format!("{days} d ago"),
        14..60 => format!("{} wk ago", days / 7),
        60..365 => format!("{} mo ago", days / 30),
        _ => format!("{} y ago", days / 365),
    }
}

fn until_label(days: i64) -> String {
    match days {
        ..=0 => "today".to_owned(),
        1 => "tomorrow".to_owned(),
        _ => format!("in {days} days"),
    }
}

fn age_range(today: Date, tasks: &[&Dated]) -> String {
    let ages = tasks.iter().map(|d| days(d.due, today));
    let (min, max) = (ages.clone().min().unwrap_or(0), ages.max().unwrap_or(0));
    if min == max {
        format!("{min} d")
    } else {
        format!("{min}–{max} d")
    }
}

fn plural<'a>(n: usize, one: &'a str, many: &'a str) -> &'a str {
    if n == 1 { one } else { many }
}

static MD_LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"!?\[([^\]]*)\]\([^)]*\)|\[\[(?:[^\]|]*\|)?([^\]]*)\]\]")
        .expect("static pattern compiles")
});

/// Task text without Markdown link syntax or emphasis, for places where it
/// cannot be a link (inside another link).
fn plain(text: &str) -> String {
    MD_LINK
        .replace_all(text, |caps: &regex::Captures<'_>| {
            caps.get(1)
                .or_else(|| caps.get(2))
                .map_or("", |m| m.as_str())
                .to_owned()
        })
        .replace(['*', '`'], "")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::test_framework;

    fn entry(path: &str, kind: &str, status: Option<&str>, title: &str, mtime: i64) -> Entry {
        Entry {
            path: path.to_owned(),
            kind: kind.to_owned(),
            active: status == Some("active"),
            archived: false,
            tags: vec![],
            title: title.to_owned(),
            mtime,
        }
    }

    fn task(
        file: &str,
        line: usize,
        text: &str,
        due: Option<&str>,
        recurrence: Option<&str>,
    ) -> OpenTask {
        OpenTask {
            file_path: file.to_owned(),
            line_no: line,
            text: text.to_owned(),
            due: due.map(|d| d.parse().unwrap()),
            recurrence: recurrence.map(str::to_owned),
            priority: usize::MAX,
        }
    }

    /// 2026-10-10T12:00:00Z
    const NOW: i64 = 1_791_633_600;

    fn render(entries: &[Entry], open: &[OpenTask]) -> String {
        let links = VaultIndex::new(
            entries
                .iter()
                .map(|e| e.path.clone())
                .chain(["projects/sd/log.md".to_owned()]),
        );
        Home {
            fw: &test_framework(),
            entries,
            open,
            today: "2026-10-10".parse().unwrap(),
            tz: &TimeZone::UTC,
            links: &links,
        }
        .render()
        .into_string()
    }

    #[test]
    fn upcoming_tasks_group_by_day_and_link_their_note() {
        let entries = [entry(
            "projects/sd/index.md",
            "project",
            Some("active"),
            "System Design",
            NOW,
        )];
        let html = render(
            &entries,
            &[
                task(
                    "projects/sd/index.md",
                    3,
                    "Interview 15:30",
                    Some("2026-10-12"),
                    None,
                ),
                task(
                    "projects/sd/index.md",
                    4,
                    "Write it down in [log](log.md)",
                    Some("2026-10-12"),
                    None,
                ),
                task(
                    "projects/sd/index.md",
                    5,
                    "Far away",
                    Some("2026-10-30"),
                    None,
                ),
            ],
        );
        assert_eq!(html.matches(r#"<div class="day">"#).count(), 1, "{html}");
        assert!(
            html.contains("<span>Mon</span><strong>12</strong>"),
            "{html}"
        );
        assert!(
            html.contains(r#"<time datetime="2026-10-12">in 2 days</time>"#),
            "{html}"
        );
        assert!(!html.contains("Far away</span>"), "{html}");
        // Relative links in task text resolve against the task's note.
        assert!(
            html.contains(r#"<a href="/projects/sd/log">log</a>"#),
            "{html}"
        );
        assert!(html.contains("2 due in the next 7 days, "), "{html}");
    }

    #[test]
    fn old_slipped_plans_fold_away_but_recurring_chores_do_not() {
        let entries = [
            entry(
                "projects/mcp.md",
                "project",
                Some("active"),
                "MCP",
                NOW - 60 * 86_400,
            ),
            entry("areas/household.md", "area", None, "Household", NOW),
            entry(
                "projects/py/index.md",
                "project",
                Some("active"),
                "Python",
                NOW,
            ),
        ];
        let html = render(
            &entries,
            &[
                task("projects/mcp.md", 1, "Phase 0", Some("2026-05-20"), None),
                task("projects/mcp.md", 2, "Phase 1", Some("2026-06-14"), None),
                task(
                    "areas/household.md",
                    1,
                    "Take out recycling",
                    Some("2026-05-02"),
                    Some("every 2 weeks"),
                ),
                task(
                    "projects/py/index.md",
                    7,
                    "Interview 18:00",
                    Some("2026-10-05"),
                    None,
                ),
            ],
        );
        assert!(html.contains("<strong>2 stale tasks</strong>"), "{html}");
        assert!(html.contains("118–143 d"), "{html}");
        assert!(html.contains("· every 2 weeks"), "{html}");
        assert!(
            html.contains(r#"<time class="age" datetime="2026-10-05">5 d</time>"#),
            "{html}"
        );
        // The fresh group leads, the stale one closes the box.
        let python = html.find("Interview 18:00").unwrap();
        let chores = html.find("Take out recycling").unwrap();
        let stale = html.find("stale tasks").unwrap();
        assert!(python < chores && chores < stale, "{html}");
        assert!(
            html.contains(r#"<span class="count warn">4</span>"#),
            "{html}"
        );
    }

    #[test]
    fn projects_count_tasks_across_a_folder_and_name_the_next_one() {
        let entries = [
            entry(
                "projects/big/index.md",
                "project",
                Some("active"),
                "Big",
                NOW - 86_400,
            ),
            entry("projects/big/notes.md", "note", None, "Notes", NOW),
            entry(
                "projects/old.md",
                "project",
                Some("active"),
                "Old",
                NOW - 40 * 86_400,
            ),
            entry("projects/done.md", "project", Some("done"), "Done", NOW),
        ];
        let mut high = task("projects/old.md", 2, "Important **thing**", None, None);
        high.priority = 1;
        let html = render(
            &entries,
            &[
                task(
                    "projects/big/index.md",
                    1,
                    "Ship it",
                    Some("2026-10-14"),
                    None,
                ),
                task("projects/big/notes.md", 9, "Undated", None, None),
                task("projects/old.md", 1, "Minor", None, None),
                high,
            ],
        );
        assert!(
            html.contains(r#"<span class="open">2 open</span>"#),
            "{html}"
        );
        assert!(html.contains("Next: Ship it · Wed 14 Oct"), "{html}");
        // The folder's freshest note dates the project.
        assert!(
            html.contains(r#"datetime="2026-10-10">today</time>"#),
            "{html}"
        );
        assert!(html.contains(r#"<li class="quiet">"#), "{html}");
        assert!(html.contains("Important thing</span>"), "{html}");
        assert!(
            !html.contains(r#"<span class="title">Done</span>"#),
            "inactive project listed: {html}"
        );
        assert!(html.contains("2 active projects."), "{html}");
    }

    #[test]
    fn recently_changed_names_the_folder_project() {
        let entries = [
            entry(
                "projects/big/index.md",
                "project",
                Some("active"),
                "Big",
                NOW - 86_400,
            ),
            entry("projects/big/notes.md", "note", None, "Notes", NOW),
            entry("README.md", "", None, "Daily", NOW + 1),
        ];
        let html = render(&entries, &[]);
        assert!(
            html.contains(
                r#"<a href="/projects/big/notes">Notes</a> <span class="where">Big</span>"#
            ),
            "{html}"
        );
        assert!(!html.contains("Daily"), "{html}");
        assert!(html.contains("Nothing due."), "{html}");
    }

    #[test]
    fn labels() {
        assert_eq!(ago_label(0), "today");
        assert_eq!(ago_label(3), "3 d ago");
        assert_eq!(ago_label(35), "5 wk ago");
        assert_eq!(ago_label(65), "2 mo ago");
        assert_eq!(until_label(1), "tomorrow");
        assert_eq!(
            plain("note in [log.md](log.md) and [[x|y]]"),
            "note in log.md and y"
        );
    }
}
