//! `sklad next`: active work items, then open tasks in date buckets (plan 12
//! §3).

use std::collections::{BTreeMap, HashMap};

use jiff::ToSpan;
use jiff::civil::Date;
use serde::Serialize;
use serde_json::{Map, Value};
use sklad_core::Document;

use crate::Framework;
use crate::classify::Role;
use crate::def::Group;
use crate::tasks::Task;

#[derive(Debug, Clone)]
pub struct NextOptions {
    /// Also show inactive work items and the `stale` and `later` buckets.
    pub all: bool,
    /// Days ahead that count as `upcoming`.
    pub horizon: i64,
    /// Days a `scheduled` date stays in `today`.
    pub stale_days: i64,
    /// At most this many tasks.
    pub limit: Option<usize>,
    /// Only this path: the file `w`, `w.md`, or anything under `w/`.
    pub within: Option<String>,
}

impl Default for NextOptions {
    fn default() -> Self {
        Self {
            all: false,
            horizon: 7,
            stale_days: 14,
            limit: None,
            within: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Bucket {
    Overdue,
    Today,
    InProgress,
    Upcoming,
    Priority,
    Stale,
    Later,
}

impl Bucket {
    /// Buckets shown only as a count unless `all` is set.
    fn hidden(self) -> bool {
        matches!(self, Self::Stale | Self::Later)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Next {
    pub today: Date,
    pub tickets: Vec<NextTicket>,
    pub tasks: Vec<NextTask>,
    /// Counts of tasks in buckets not listed.
    pub hidden: BTreeMap<Bucket, usize>,
}

/// An entry of a kind with `next` and `state`.
#[derive(Debug, Clone, Serialize)]
pub struct NextTicket {
    pub kind: String,
    pub id: String,
    pub path: String,
    pub title: String,
    pub state: String,
    /// Position in the state's `active` list; inactive states rank after.
    pub rank: usize,
    /// The first block of the `next.summary` section.
    pub next_action: Option<String>,
    /// The kind's other fields; `null` when absent.
    pub fields: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NextTask {
    #[serde(flatten)]
    pub task: Task,
    pub bucket: Bucket,
    pub owner: Option<Owner>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Owner {
    pub kind: String,
    pub id: String,
    pub title: String,
}

impl Framework {
    pub fn next(&self, docs: &[Document], today: Date, opts: &NextOptions) -> Next {
        let by_path: HashMap<&str, &Document> = docs.iter().map(|d| (d.path.as_str(), d)).collect();
        let within = |p: &str| opts.within.as_deref().is_none_or(|w| within(p, w));
        let mut tickets = Vec::new();
        let mut tasks = Vec::new();
        let mut hidden = BTreeMap::new();
        for doc in docs.iter().filter(|d| within(&d.path)) {
            let Some(c) = self.classify(&doc.path).filter(|c| !c.archived) else {
                continue;
            };
            if c.role == Role::Entry
                && let Some(ticket) = self.ticket(doc, &c.kind, &c.id, opts.all)
            {
                tickets.push(ticket);
            }
            let owner_entry = self
                .owner(&doc.path)
                .map(|o| (by_path.get(o.entry.as_str()).copied(), o));
            let owner_rank = self.owner_rank(owner_entry.as_ref().and_then(|(d, _)| *d));
            let owner = owner_entry.map(|(entry, o)| Owner {
                title: entry.map_or(o.id.clone(), |d| d.title.clone()),
                kind: o.kind,
                id: o.id,
            });
            for task in self.parse_tasks(doc) {
                let Some(bucket) = self.bucket(&task, today, opts) else {
                    continue;
                };
                if bucket.hidden() && !opts.all {
                    *hidden.entry(bucket).or_insert(0) += 1;
                    continue;
                }
                tasks.push((
                    owner_rank,
                    NextTask {
                        task,
                        bucket,
                        owner: owner.clone(),
                    },
                ));
            }
        }
        tickets.sort_by(|a, b| (a.rank, &a.path).cmp(&(b.rank, &b.path)));
        let rank = |(owner_rank, t): &(usize, NextTask)| {
            let def = self.tasks.as_ref();
            (
                t.bucket,
                *owner_rank,
                t.task.due.or(t.task.scheduled).is_none(),
                t.task.due.or(t.task.scheduled),
                t.task
                    .priority
                    .as_deref()
                    .and_then(|p| def?.priority_rank(p))
                    .unwrap_or(usize::MAX),
                t.task.path.clone(),
                t.task.line,
            )
        };
        tasks.sort_by_cached_key(rank);
        let mut tasks: Vec<NextTask> = tasks.into_iter().map(|(_, t)| t).collect();
        if let Some(limit) = opts.limit {
            tasks.truncate(limit);
        }
        Next {
            today,
            tickets,
            tasks,
            hidden,
        }
    }

    fn ticket(&self, doc: &Document, kind: &str, id: &str, all: bool) -> Option<NextTicket> {
        let kind = self.kind(kind)?;
        let summary = kind.next.as_deref()?;
        let state = kind.state.as_ref()?;
        let value = doc.frontmatter.get(&state.field)?.as_str()?;
        let rank = match state.group(value)? {
            Group::Active => state.active.iter().position(|v| v == value)?,
            Group::Inactive if all => {
                state.active.len() + state.inactive.iter().position(|v| v == value)?
            }
            _ => return None,
        };
        let next_action = doc
            .sections
            .iter()
            .find(|s| s.trail.last().is_some_and(|t| t == summary))
            .and_then(|s| s.blocks.first())
            .map(|b| b.plain.replace('\n', " "));
        let fields = kind
            .fields
            .iter()
            .filter(|f| f.name != state.field)
            .map(|f| {
                let v = doc.frontmatter.get(&f.name).cloned().unwrap_or(Value::Null);
                (f.name.clone(), v)
            })
            .collect();
        Some(NextTicket {
            kind: kind.name.clone(),
            id: id.to_owned(),
            path: doc.path.clone(),
            title: doc.title.clone(),
            state: value.to_owned(),
            rank,
            next_action,
            fields,
        })
    }

    /// The owner's `[tasks] owner_priority` on the task priority scale; 0
    /// ranks highest. Without that setting every owner ranks the same.
    fn owner_rank(&self, entry: Option<&Document>) -> usize {
        let Some(def) = self.tasks.as_ref() else {
            return 0;
        };
        let Some(o) = def.owner_priority.as_ref() else {
            return 0;
        };
        entry
            .and_then(|d| d.frontmatter.get(&o.field)?.as_str())
            .and_then(|v| def.priority_rank(v))
            .or_else(|| def.priority_rank(&o.default))
            .unwrap_or(0)
    }

    /// `None` for a task that is not open.
    fn bucket(&self, t: &Task, today: Date, opts: &NextOptions) -> Option<Bucket> {
        let def = self.tasks.as_ref()?;
        if !def.is_open(&t.state) {
            return None;
        }
        let horizon = today.saturating_add(opts.horizon.days());
        let stale_from = today.saturating_sub(opts.stale_days.days());
        let started = def.open.first().is_some_and(|first| *first != t.state);
        let high = t.priority.as_ref().is_some_and(|p| def.high.contains(p));
        // ADR 0001 §7: a later start hides the task first; "undated" means
        // no due and no scheduled date.
        if t.start.is_some_and(|s| s > today) {
            return Some(Bucket::Later);
        }
        Some(match (t.due, t.scheduled) {
            (Some(due), _) if due < today => Bucket::Overdue,
            (Some(due), _) if due == today => Bucket::Today,
            (_, Some(s)) if s <= today && s >= stale_from => Bucket::Today,
            _ if started => Bucket::InProgress,
            (Some(due), _) if due <= horizon => Bucket::Upcoming,
            (None, None) if high => Bucket::Priority,
            (None, Some(s)) if s < stale_from => Bucket::Stale,
            _ => Bucket::Later,
        })
    }
}

/// `path` is `w`, `w.md`, or lies under `w/`.
fn within(path: &str, w: &str) -> bool {
    let w = w.trim_end_matches('/');
    w.is_empty()
        || path == w
        || path
            .strip_prefix(w)
            .is_some_and(|r| r == ".md" || r.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use jiff::civil::date;

    use super::*;

    const DEF: &str = r#"
version = 1
[kinds.ticket]
dir = "tickets/{slug}"
entry = "TICKET.md"
next = { summary = "Next action" }
[kinds.ticket.fields]
state = { type = "enum", values = ["intake", "in-progress", "ready", "done"] }
project = { type = "text" }
[kinds.ticket.state]
field = "state"
active = ["in-progress", "ready"]
inactive = ["intake"]
done = ["done"]
[kinds.note]
file = "notes/{slug}.md"
[tasks]
markers = { " " = "open", "/" = "in-progress", "x" = "done" }
open = ["open", "in-progress"]
high = ["highest", "high"]
owner_priority = { field = "priority", default = "medium" }
[tasks.fields]
due = { type = "date", syntax = ["@due({})"] }
scheduled = { type = "date", syntax = ["@scheduled({})"] }
start = { type = "date", syntax = ["@start({})"] }
priority = { type = "enum", values = ["highest", "high", "medium", "low", "lowest"], syntax = ["@priority({})"] }
"#;

    fn doc(path: &str, src: &str) -> Document {
        Document::parse(path, src.as_bytes()).unwrap()
    }

    fn docs() -> Vec<Document> {
        vec![
            doc(
                "tickets/b/TICKET.md",
                "---\nstate: ready\n---\n# Bee\n\n## Next action\n\nDo the\nthing.\n",
            ),
            doc(
                "tickets/a/TICKET.md",
                "---\nstate: in-progress\nproject: x\n---\n# Ay\n",
            ),
            doc("tickets/c/TICKET.md", "---\nstate: intake\n---\n# Cee\n"),
            doc("tickets/d/TICKET.md", "---\nstate: done\n---\n# Dee\n"),
            doc(
                "notes/n.md",
                "# Note\n\n\
                 - [ ] late @due(2026-11-20) @priority(low)\n\
                 - [ ] late urgent @due(2026-11-20) @priority(highest)\n\
                 - [ ] due today @due(2026-11-26)\n\
                 - [ ] scheduled recently @scheduled(2026-11-20)\n\
                 - [/] started\n\
                 - [ ] soon @due(2026-11-30)\n\
                 - [ ] important @priority(high)\n\
                 - [ ] old plan @scheduled(2026-10-01)\n\
                 - [ ] far @due(2027-01-01)\n\
                 - [ ] someday\n\
                 - [ ] not yet @start(2026-12-01) @due(2026-11-30)\n\
                 - [ ] begun @start(2026-11-01) @priority(high)\n\
                 - [ ] hidden until later @start(2026-12-01) @due(2026-11-20)\n\
                 - [x] finished @due(2026-11-01)\n",
            ),
            doc("tickets/a/LOG.md", "- [ ] member task\n"),
            doc("archive/notes/z.md", "- [ ] archived @due(2026-01-01)\n"),
            doc("loose.md", "- [ ] unclassified @due(2026-01-01)\n"),
        ]
    }

    fn fw() -> Framework {
        Framework::from_source(DEF, BTreeMap::new()).unwrap()
    }

    #[test]
    fn tickets_by_rank_then_path() {
        let next = fw().next(&docs(), date(2026, 11, 26), &NextOptions::default());
        let got: Vec<(&str, usize)> = next
            .tickets
            .iter()
            .map(|t| (t.id.as_str(), t.rank))
            .collect();
        assert_eq!(got, [("a", 0), ("b", 1)]);
        assert_eq!(
            next.tickets[1].next_action.as_deref(),
            Some("Do the thing.")
        );
        assert_eq!(next.tickets[0].fields["project"], "x");
        let all = NextOptions {
            all: true,
            ..NextOptions::default()
        };
        let next = fw().next(&docs(), date(2026, 11, 26), &all);
        assert_eq!(
            next.tickets.last().map(|t| (t.id.as_str(), t.rank)),
            Some(("c", 2))
        );
    }

    #[test]
    fn tasks_in_buckets() {
        let next = fw().next(&docs(), date(2026, 11, 26), &NextOptions::default());
        let got: Vec<(Bucket, &str)> = next
            .tasks
            .iter()
            .map(|t| (t.bucket, t.task.text.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (Bucket::Overdue, "late urgent"),
                (Bucket::Overdue, "late"),
                (Bucket::Today, "scheduled recently"),
                (Bucket::Today, "due today"),
                (Bucket::InProgress, "started"),
                (Bucket::Upcoming, "soon"),
                (Bucket::Priority, "important"),
                (Bucket::Priority, "begun"),
            ]
        );
        assert_eq!(
            next.hidden,
            BTreeMap::from([(Bucket::Stale, 1), (Bucket::Later, 5)])
        );
        let owner = next.tasks[0].owner.as_ref().unwrap();
        assert_eq!(
            (owner.kind.as_str(), owner.title.as_str()),
            ("note", "Note")
        );
    }

    #[test]
    fn owner_priority_outranks_task_priority() {
        let mut docs = docs();
        docs.push(doc(
            "notes/low.md",
            "---\npriority: low\n---\n# Low\n\n- [ ] low owner @priority(highest)\n",
        ));
        docs.push(doc(
            "notes/high.md",
            "---\npriority: high\n---\n# High\n\n- [ ] high owner @priority(high)\n",
        ));
        docs.push(doc(
            "notes/odd.md",
            "---\npriority: whenever\n---\n# Odd\n\n- [ ] odd owner @priority(highest)\n",
        ));
        let next = fw().next(&docs, date(2026, 11, 26), &NextOptions::default());
        let got: Vec<&str> = next
            .tasks
            .iter()
            .filter(|t| t.bucket == Bucket::Priority)
            .map(|t| t.task.text.as_str())
            .collect();
        // notes/n.md has no priority and, like `whenever`, counts as medium.
        assert_eq!(
            got,
            ["high owner", "odd owner", "important", "begun", "low owner"]
        );
    }

    #[test]
    fn member_owner_priority_outranks_due_date() {
        let docs = [
            doc("tickets/a/TICKET.md", "---\npriority: high\n---\n# Ay\n"),
            doc(
                "tickets/a/LOG.md",
                "---\npriority: low\n---\n- [ ] member task @due(2026-11-25)\n",
            ),
            doc("notes/n.md", "- [ ] earlier due @due(2026-11-20)\n"),
        ];
        let next = fw().next(&docs, date(2026, 11, 26), &NextOptions::default());
        let got: Vec<_> = next
            .tasks
            .iter()
            .map(|t| (t.bucket, t.task.text.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (Bucket::Overdue, "member task"),
                (Bucket::Overdue, "earlier due"),
            ]
        );
    }

    #[test]
    fn owner_priority_default_must_be_a_priority() {
        let def = DEF.replace("default = \"medium\"", "default = \"meh\"");
        let err = Framework::from_source(&def, BTreeMap::new()).unwrap_err();
        assert!(
            err.to_string().contains("`meh` is not a priority value"),
            "{err}"
        );
    }

    #[test]
    fn within_matches_whole_segments() {
        assert!(within("projects/alpha.md", "projects/alpha"));
        assert!(within("projects/alpha/notes.md", "projects/alpha/"));
        assert!(within("projects/alpha", "projects/alpha"));
        assert!(!within("projects/alpha-two.md", "projects/alpha"));
        assert!(!within("projects/alphabet/x.md", "projects/alpha"));
        assert!(within("anything.md", ""));
    }

    #[test]
    fn json_shape() {
        let opts = NextOptions {
            all: true,
            within: Some("tickets/".to_owned()),
            ..NextOptions::default()
        };
        let next = fw().next(&docs(), date(2026, 11, 26), &opts);
        let json = serde_json::to_value(&next).unwrap();
        assert_eq!(json["today"], "2026-11-26");
        assert_eq!(json["tickets"][0]["path"], "tickets/a/TICKET.md");
        let task = &json["tasks"][0];
        assert_eq!(task["bucket"], "later");
        assert_eq!(task["path"], "tickets/a/LOG.md");
        assert_eq!(task["owner"]["title"], "Ay");
        assert_eq!(task["due"], serde_json::Value::Null);
        assert_eq!(json["hidden"], serde_json::json!({}));
    }
}
