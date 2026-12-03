//! The plan-12 definition against a synthetic vault.

use std::collections::BTreeMap;
use std::path::PathBuf;

use jiff::civil::date;
use serde_json::json;
use sklad_core::{Document, Vault, Walk};
use sklad_framework::{Bucket, Framework, NewError, NewOptions, NextOptions, Role};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/vault")
}

fn load() -> (Framework, Walk) {
    let fw = Framework::load(&root()).unwrap();
    let exclude = fw.exclude();
    let exclude: Vec<&str> = exclude.iter().map(String::as_str).collect();
    let walk = Vault::walk(&root(), &exclude);
    assert!(walk.errors.is_empty(), "{:?}", walk.errors);
    (fw, walk)
}

#[test]
fn ignored_members_are_never_walked() {
    let (_, walk) = load();
    assert!(walk.files.iter().all(|f| !f.contains("/artifacts/")));
    assert!(walk.files.iter().all(|f| !f.starts_with(".kb/")));
}

#[test]
fn classification_counts() {
    let (fw, walk) = load();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for f in &walk.files {
        let key = match fw.classify(f) {
            Some(c) => format!(
                "{}{}{}",
                c.kind,
                if c.role == Role::Member {
                    " member"
                } else {
                    ""
                },
                if c.archived { " archived" } else { "" }
            ),
            None => "-".to_owned(),
        };
        *counts.entry(key).or_default() += 1;
    }
    let want: BTreeMap<String, usize> = [
        ("-", 5),
        ("area", 1),
        ("inbox", 2),
        ("journal", 1),
        ("person", 1),
        ("project", 4),
        ("project archived", 1),
        ("project member", 3),
        ("reference", 3),
        ("ticket", 5),
        ("ticket archived", 2),
        ("ticket member", 4),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    assert_eq!(counts, want);
}

#[test]
fn check_reports_each_rule() {
    let (fw, walk) = load();
    let got: Vec<(String, Option<usize>, String)> = fw
        .check(&walk.documents, &walk.files)
        .into_iter()
        .map(|v| (v.path, v.line, v.rule))
        .collect();
    let want = [
        ("AGENTS.md", Some(7), "conventions.stale"),
        (
            "archive/tickets/2026-10-02_reopened/TICKET.md",
            Some(2),
            "place.archived_state",
        ),
        ("areas/household.md", Some(8), "task.done_date"),
        ("areas/household.md", Some(9), "task.token"),
        ("inbox/2026-11-23-no-date.md", None, "fm.required"),
        ("inbox/loose-note.md", None, "place.unclassified"),
        ("journal/2026/11/2026-11-25.md", Some(8), "task.token"),
        ("journal/2026/11/2026-11-31.md", None, "place.unclassified"),
        ("people/someone.md", Some(7), "policy.email_address"),
        ("projects/alpha.md", Some(9), "link.noncanonical"),
        ("projects/alpha.md", Some(9), "link.noncanonical"),
        ("projects/beta/notes.md", Some(3), "fm.unknown"),
        ("projects/delta", None, "dir.entry_missing"),
        ("projects/gamma.md", None, "place.both_forms"),
        (
            "reference/linux/systemd-timers.md",
            Some(8),
            "link.ambiguous",
        ),
        ("reference/linux/systemd-timers.md", Some(8), "link.anchor"),
        ("reference/linux/systemd-timers.md", Some(8), "link.broken"),
        (
            "reference/linux/systemd-timers.md",
            Some(8),
            "link.noncanonical",
        ),
        (
            "tickets/2026-11-01_finished/TICKET.md",
            Some(2),
            "place.done_outside",
        ),
        (
            "tickets/2026-11-02_broken/TICKET.md",
            None,
            "section.required",
        ),
        (
            "tickets/2026-11-02_broken/TICKET.md",
            None,
            "section.required",
        ),
        (
            "tickets/2026-11-02_broken/TICKET.md",
            None,
            "section.required",
        ),
        (
            "tickets/2026-11-02_broken/TICKET.md",
            None,
            "section.required",
        ),
        ("tickets/2026-11-02_broken/TICKET.md", Some(3), "fm.parse"),
        ("tickets/2026-11-03_typed/TICKET.md", Some(2), "fm.type"),
        ("tickets/2026-11-03_typed/TICKET.md", Some(3), "fm.type"),
        ("tickets/2026-11-20_example/stray.md", None, "dir.member"),
        (
            "tickets/know-12_another/TICKET.md",
            None,
            "section.required",
        ),
        ("tickets/know-12_another/TICKET.md", Some(4), "fm.ref"),
        (
            "tickets/know-12_another/TICKET.md",
            Some(17),
            "section.required",
        ),
    ];
    let want: Vec<(String, Option<usize>, String)> = want
        .iter()
        .map(|(p, l, r)| ((*p).to_owned(), *l, (*r).to_owned()))
        .collect();
    assert_eq!(got, want);
}

/// Frontmatter, task and policy messages name keys, never values; link
/// messages name their targets.
#[test]
fn messages_never_echo_values() {
    let (fw, walk) = load();
    let text: Vec<String> = fw
        .check(&walk.documents, &walk.files)
        .into_iter()
        .filter(|v| !v.rule.starts_with("link."))
        .map(|v| v.message)
        .collect();
    let text = text.join("\n");
    for value in [
        "someone@",
        "waiting",
        "bogus-value",
        "projects/alpha.md",
        "2026-13-01",
    ] {
        assert!(!text.contains(value), "`{value}` leaked into\n{text}");
    }
}

#[test]
fn fixing_the_block_clears_conventions_stale() {
    let (fw, mut walk) = load();
    let agents = walk
        .documents
        .iter_mut()
        .find(|d| d.path == "AGENTS.md")
        .unwrap();
    let fixed = fw.fix_conventions_block(&agents.raw).unwrap();
    assert!(
        fixed.starts_with("# Agents\n\n## Editing Rules\n\nAsk before moving inbox items.\n\n")
    );
    *agents = Document::parse("AGENTS.md", fixed.as_bytes()).unwrap();
    let rules: Vec<String> = fw
        .check(&walk.documents, &walk.files)
        .into_iter()
        .filter(|v| v.path == "AGENTS.md")
        .map(|v| v.rule)
        .collect();
    assert!(rules.is_empty(), "{rules:?}");
    assert!(fixed.contains("| `ticket` (Tickets) | `tickets/{handle}_{slug}/TICKET.md` |"));
    let mcp = fw.mcp_instructions(walk.documents.iter().find(|d| d.path == "AGENTS.md"));
    assert!(
        mcp.ends_with("## Editing Rules\n\nAsk before moving inbox items.\n"),
        "{mcp}"
    );
}

#[test]
fn next_lists_active_tickets_then_tasks() {
    let (fw, walk) = load();
    let next = fw.next(&walk.documents, date(2026, 11, 26), &NextOptions::default());
    let tickets: Vec<(&str, &str, usize)> = next
        .tickets
        .iter()
        .map(|t| (t.id.as_str(), t.state.as_str(), t.rank))
        .collect();
    assert_eq!(
        tickets,
        [
            ("2026-11-20_example", "in-progress", 0),
            ("know-12_another", "ready", 1)
        ]
    );
    let tasks: Vec<(Bucket, &str, &str)> = next
        .tasks
        .iter()
        .map(|t| (t.bucket, t.task.path.as_str(), t.task.text.as_str()))
        .collect();
    assert_eq!(
        tasks,
        [
            (
                Bucket::Overdue,
                "projects/alpha.md",
                "File the upstream issue"
            ),
            (Bucket::Today, "areas/household.md", "Renew the certificate"),
            (Bucket::InProgress, "projects/alpha.md", "Draft the outline"),
            (
                Bucket::Upcoming,
                "tickets/2026-11-20_example/steps/01-first-step.md",
                "Write the parser"
            ),
            (
                Bucket::Upcoming,
                "journal/2026/11/2026-11-25.md",
                "Book the venue"
            ),
            (Bucket::Priority, "projects/alpha.md", "Plan the next step"),
        ]
    );
    let json = serde_json::to_value(&next).unwrap();
    assert_eq!(json["hidden"], json!({"stale": 1, "later": 2}));
    assert_eq!(
        json["tickets"][0]["next_action"],
        "Run the migration dry run and compare counts."
    );
    assert_eq!(
        json["tickets"][0]["fields"],
        json!({"tags": ["x"], "issue": null, "project": "alpha"})
    );
    assert_eq!(
        json["tasks"][3]["owner"],
        json!({"kind": "ticket", "id": "2026-11-20_example", "title": "Example ticket"})
    );
}

fn opts(bind: &[(&str, &str)]) -> NewOptions {
    NewOptions {
        now: date(2026, 11, 26)
            .at(10, 15, 0, 0)
            .to_zoned_datetime(jiff::tz::TimeZone::UTC)
            .unwrap(),
        bind: bind
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
        set: Vec::new(),
        path: None,
    }
}

#[test]
fn new_unit_paths_and_content() {
    let (fw, walk) = load();
    let new = |name: &str, title: &str, o: &NewOptions| fw.new_unit(name, title, o, &walk.files);

    let f = new("project", "Learning German", &opts(&[])).unwrap();
    assert_eq!(f.path, "projects/learning-german.md");
    assert!(f.content.starts_with(
        "---\nstatus: active\ntags: []\nstarted: 2026-11-26\n---\n\n# Learning German\n"
    ));

    let f = new("reference", "Journald basics", &opts(&[("path", "linux")])).unwrap();
    assert_eq!(f.path, "reference/linux/journald-basics.md");
    let f = new("reference", "Journald basics", &opts(&[])).unwrap();
    assert_eq!(f.path, "reference/journald-basics.md");

    let f = new("journal", "", &opts(&[])).unwrap();
    assert_eq!(f.path, "journal/2026/11/2026-11-26.md");
    assert!(f.content.contains("# 2026-11-26 Thursday"));
    let mut journal = opts(&[]);
    journal.now = date(2026, 11, 25)
        .at(9, 0, 0, 0)
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .unwrap();
    let f = new("journal", "", &journal).unwrap();
    assert!(f.existing && f.content.is_empty());

    let f = new("inbox", "Printer idea", &opts(&[])).unwrap();
    assert_eq!(f.path, "inbox/2026-11-26-printer-idea.md");
    assert!(f.content.contains("captured: 2026-11-26T10:15\n"));

    let f = new("ticket", "Backup rotation", &opts(&[])).unwrap();
    assert_eq!(f.path, "tickets/2026-11-26_backup-rotation/TICKET.md");
    assert!(f.content.contains("state: intake\n") && f.content.contains("issue:\n"));

    let f = new("ticket", "Backup rotation", &opts(&[("n", "12")])).unwrap();
    assert_eq!(f.path, "tickets/know-12_backup-rotation/TICKET.md");
    assert!(
        f.content.contains("issue: example/kb#12\n"),
        "{}",
        f.content
    );

    let mut set = opts(&[]);
    set.set = vec![("tags".to_owned(), json!(["a", "b"]))];
    let f = new("area", "Garden", &set).unwrap();
    assert_eq!(
        f.content,
        "---\ntags: [a, b]\n---\n\n# Garden\n\n## Notes\n"
    );
    set.set = vec![("status".to_owned(), json!("nope"))];
    assert!(matches!(
        new("project", "X", &set),
        Err(NewError::Set { .. })
    ));
    set.set = vec![("colour".to_owned(), json!("red"))];
    assert!(matches!(
        new("project", "X", &set),
        Err(NewError::Set { .. })
    ));

    let mut refs = opts(&[]);
    refs.set = vec![("project".to_owned(), json!("alpha"))];
    assert!(new("ticket", "Linked", &refs).is_ok());
    refs.set = vec![("project".to_owned(), json!("ghost"))];
    let Err(NewError::Invalid(v)) = new("ticket", "Linked", &refs) else {
        panic!("a dangling ref must fail");
    };
    assert_eq!(v[0].rule, "fm.ref");

    let mut session = opts(&[]);
    assert_eq!(
        new("session", "Kickoff", &session),
        Err(NewError::PathRequired("session".to_owned()))
    );
    session.path = Some("projects/alpha/kickoff.md".to_owned());
    let f = new("session", "Kickoff", &session).unwrap();
    assert_eq!(f.content, "# Kickoff\n\nDate: 2026-11-26\n\n## Notes\n");
    session.path = Some("nowhere/kickoff.md".to_owned());
    assert!(matches!(
        new("session", "K", &session),
        Err(NewError::Unclassified(_))
    ));
}

#[test]
fn new_unit_refuses_collisions() {
    let (fw, walk) = load();
    let new = |name: &str, title: &str| fw.new_unit(name, title, &opts(&[]), &walk.files);
    assert_eq!(
        new("project", "Alpha"),
        Err(NewError::Exists("projects/alpha.md".to_owned()))
    );
    assert_eq!(
        new("project", "Beta"),
        Err(NewError::Exists("projects/beta".to_owned()))
    );
    assert_eq!(
        new("project", "Old"),
        Err(NewError::Exists("archive/projects/old.md".to_owned()))
    );
    assert_eq!(new("nope", "X"), Err(NewError::Unknown("nope".to_owned())));
    assert_eq!(
        fw.new_unit(
            "ticket",
            "X",
            &opts(&[("handle", "bad handle")]),
            &walk.files
        ),
        Err(NewError::Unclassified(
            "tickets/bad handle_x/TICKET.md".to_owned()
        ))
    );
}
