//! Runs the `sklad` binary against the synthetic vault in `tests/fixtures/vault`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Instant;

use serde_json::Value;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/vault")
}

/// A fresh copy of the fixture, for commands that write.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    copy(&fixture(), &dir);
    dir
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn kb_in(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sklad"))
        .current_dir(cwd)
        .env_remove("KB_ROOT")
        .args(args)
        .output()
        .unwrap()
}

fn kb(root: &Path, args: &[&str]) -> Output {
    let mut all = vec!["--root", root.to_str().unwrap()];
    all.extend(args);
    kb_in(Path::new(env!("CARGO_MANIFEST_DIR")), &all)
}

fn code(out: &Output) -> i32 {
    out.status.code().unwrap()
}

fn stdout(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8(out.stderr.clone()).unwrap()
}

fn json(out: &Output) -> Value {
    assert_eq!(code(out), 0, "{}", stderr(out));
    serde_json::from_slice(&out.stdout).unwrap()
}

fn paths(list: &Value, key: &str) -> Vec<String> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|v| v[key].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn search_prints_grep_style_lines_and_json() {
    let out = kb(&fixture(), &["search", "calendar"]);
    assert_eq!(code(&out), 0);
    let first = stdout(&out).lines().next().unwrap().to_owned();
    assert!(
        first.starts_with("reference/linux/systemd-timers.md:9-11  Calendar events  "),
        "{first}"
    );

    let v = json(&kb(
        &fixture(),
        &["--json", "search", "calendar", "--limit", "1"],
    ));
    assert_eq!(v["query"], "calendar");
    assert_eq!(v["semantic"], "off");
    let hit = &v["hits"][0];
    let score = hit["score"].to_string();
    assert!(
        score.split('.').nth(1).is_none_or(|d| d.len() <= 3),
        "{score}"
    );
    let mut keys: Vec<&str> = hit
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "anchor", "heading", "lines", "path", "score", "snippet", "title"
        ]
    );
    assert_eq!(hit["lines"], serde_json::json!([9, 11]));
    assert_eq!(hit["heading"], serde_json::json!(["Calendar events"]));
    assert_eq!(v["hits"].as_array().unwrap().len(), 1);

    let none = json(&kb(&fixture(), &["search", "zzzqqq", "--json"]));
    assert_eq!(none["hits"], serde_json::json!([]));
}

#[test]
fn search_and_query_filters() {
    let hits = |args: &[&str]| {
        let mut all = vec!["--json", "search", "alpha", "--per-doc", "1"];
        all.extend(args);
        let mut p = paths(&json(&kb(&fixture(), &all))["hits"], "path");
        p.sort();
        p
    };
    assert_eq!(
        hits(&[]),
        [
            "README.md",
            "projects/alpha.md",
            "projects/beta/index.md",
            "reference/linux/systemd-timers.md",
            "tickets/2026-11-20_backup-rotation/TICKET.md",
        ]
    );
    assert_eq!(
        hits(&["--path", "projects/**"]),
        ["projects/alpha.md", "projects/beta/index.md"]
    );
    assert_eq!(
        hits(&["--not-path", "projects/**", "--not-path", "README.md"]),
        [
            "reference/linux/systemd-timers.md",
            "tickets/2026-11-20_backup-rotation/TICKET.md"
        ]
    );
    assert_eq!(
        hits(&["--where", "tags eq home"]),
        ["projects/alpha.md", "reference/linux/systemd-timers.md"]
    );
    assert_eq!(
        hits(&["--kind", "project"]),
        ["projects/alpha.md", "projects/beta/index.md"]
    );
    assert_eq!(
        hits(&["--kind", "project", "--state", "active"]),
        ["projects/alpha.md"]
    );
    assert_eq!(
        hits(&[
            "--kind",
            "project",
            "--filter",
            r#"{"any":[{"path":["reference/**"]},{"where":[{"key":"status","op":"eq","value":"paused"}]}]}"#
        ]),
        ["projects/beta/index.md"]
    );

    let v = json(&kb(
        &fixture(),
        &[
            "query",
            "--kind",
            "ticket",
            "--state",
            "active",
            "--fields",
            "state,project",
            "--json",
        ],
    ));
    assert_eq!(
        v["docs"],
        serde_json::json!([{
            "path": "tickets/2026-11-20_backup-rotation/TICKET.md",
            "title": "Backup rotation",
            "fields": {"state": "in-progress", "project": "alpha"}
        }])
    );
    let v = json(&kb(
        &fixture(),
        &[
            "query",
            "--kind",
            "project",
            "--sort",
            "started:desc",
            "--json",
        ],
    ));
    assert_eq!(
        paths(&v["docs"], "path"),
        ["projects/beta/index.md", "projects/alpha.md"]
    );
    assert_eq!(v["docs"][0]["fields"], serde_json::json!({}));

    let out = kb(
        &fixture(),
        &["query", "--where", "status=active", "--fields", "status"],
    );
    assert_eq!(stdout(&out), "projects/alpha.md  Alpha  status=active\n");

    for bad in [
        &["query", "--where", "status like x"][..],
        &["query", "--kind", "nope"],
        &["query", "--state", "active"],
        &["query", "--filter", "{\"paths\":[]}"],
        &["query", "--path", "a/[b"],
        &["query", "--sort", "started:DESC"],
        &["query", "--sort", ":desc"],
        &["query", "--filter", "[]"],
        &["links", "projects/alpha.md", "--depth", "5"],
        &["check", "nosuchdir"],
        &["search"],
    ] {
        assert_eq!(code(&kb(&fixture(), bad)), 2, "{bad:?}");
    }
}

#[test]
fn links_and_related() {
    let v = json(&kb(
        &fixture(),
        &["links", "projects/alpha.md", "--json", "--depth", "2"],
    ));
    assert_eq!(v["out"].as_array().unwrap().len(), 1);
    assert_eq!(
        v["out"][0]["target"],
        serde_json::json!({"resolved": {"path": "reference/linux/systemd-timers.md", "anchor": "calendar-events"}})
    );
    let mut inbound = paths(&v["in"], "path");
    inbound.sort();
    assert_eq!(
        inbound,
        [
            "README.md",
            "projects/beta/index.md",
            "reference/linux/systemd-timers.md"
        ]
    );
    assert!(!v["neighbours"].as_array().unwrap().is_empty());

    let out = kb(&fixture(), &["links", "projects/alpha.md", "--out"]);
    assert_eq!(
        stdout(&out),
        "out\n  projects/alpha.md:9  -> reference/linux/systemd-timers.md#calendar-events\n"
    );
    let v = json(&kb(
        &fixture(),
        &["links", "projects/alpha.md", "--unresolved", "--json"],
    ));
    assert_eq!(v["out"], serde_json::json!([]));
    assert_eq!(code(&kb(&fixture(), &["links", "projects/none.md"])), 2);

    let v = json(&kb(&fixture(), &["related", "projects/alpha.md", "--json"]));
    assert_eq!(v["related"][0]["path"], "reference/linux/systemd-timers.md");

    let v = json(&kb(&fixture(), &["stats", "--json"]));
    assert_eq!(v["docs"], 9);
}

#[test]
fn next_lists_tickets_and_tasks() {
    let v = json(&kb(
        &fixture(),
        &["next", "--today", "2026-11-26", "--json"],
    ));
    assert_eq!(v["today"], "2026-11-26");
    assert_eq!(v["tickets"].as_array().unwrap().len(), 1);
    assert_eq!(v["tickets"][0]["id"], "2026-11-20_backup-rotation");
    assert_eq!(v["tickets"][0]["next_action"], "Write the rotation script.");
    let buckets: Vec<&str> = v["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["bucket"].as_str().unwrap())
        .collect();
    assert_eq!(buckets, ["overdue", "in-progress", "upcoming", "upcoming"]);
    assert_eq!(v["tasks"][0]["path"], "projects/alpha.md");
    assert_eq!(v["tasks"][0]["line"], 13);

    let text = stdout(&kb(&fixture(), &["next", "--today", "2026-11-26"]));
    assert!(
        text.starts_with(
            "Tickets\n  in-progress  Backup rotation  tickets/2026-11-20_backup-rotation/\n"
        ),
        "{text}"
    );
    // Tasks sit under their bucket; the location column lines up after the
    // task text across buckets.
    let task_lines: Vec<&str> = text
        .lines()
        .skip_while(|l| !l.starts_with("Tasks"))
        .filter(|l| l.starts_with("    "))
        .collect();
    assert_eq!(task_lines.len(), 4, "{text}");
    let column = |l: &str| l.rfind("  ").unwrap();
    assert!(
        task_lines
            .iter()
            .all(|l| column(l) == column(task_lines[0])),
        "{text}"
    );
    assert!(text.contains("next: Write the rotation script."));
    assert!(
        text.contains("Tasks · 2026-11-26\n  overdue\n    2026-"),
        "{text}"
    );
    assert!(text.contains("\n  upcoming\n    "), "{text}");
    assert!(!text.contains('\x1b'), "no styles when piped: {text}");

    let v = json(&kb(
        &fixture(),
        &[
            "next",
            "--today",
            "2026-11-26",
            "--json",
            "--in",
            "tickets/2026-11-20_backup-rotation",
        ],
    ));
    assert_eq!(
        paths(&v["tasks"], "path"),
        ["tickets/2026-11-20_backup-rotation/LOG.md"]
    );

    let v = json(&kb(
        &fixture(),
        &["next", "--today", "2026-11-26", "--all", "--json"],
    ));
    assert_eq!(v["tickets"].as_array().unwrap().len(), 2);
}

#[test]
fn check_exit_codes_and_fix() {
    let out = kb(&fixture(), &["check"]);
    assert_eq!(code(&out), 1);
    assert_eq!(
        stdout(&out),
        "AGENTS.md:7: error conventions.stale the generated block differs from the definition; run `sklad check --fix`\n"
    );
    let v: Value = serde_json::from_slice(&kb(&fixture(), &["check", "--json"]).stdout).unwrap();
    assert_eq!(v["violations"][0]["rule"], "conventions.stale");
    assert_eq!(
        code(&kb(&fixture(), &["check", "projects", "README.md"])),
        0
    );

    let dir = scratch("check-fix");
    let out = kb(&dir, &["check", "--fix"]);
    assert_eq!(code(&out), 0, "{}", stdout(&out));
    let fixed = std::fs::read_to_string(dir.join("AGENTS.md")).unwrap();
    assert!(fixed.starts_with(
        "# Agents\n\n## Editing Rules\n\nKeep notes short.\n\n<!-- kb:conventions:begin"
    ));
    assert!(!fixed.contains("out of date"));
    assert_eq!(code(&kb(&dir, &["check", "--fix"])), 0);
    assert_eq!(
        std::fs::read_to_string(dir.join("AGENTS.md")).unwrap(),
        fixed
    );
    assert_eq!(code(&kb(&dir, &["check"])), 0);

    // Error-level violations exit 1, the check failing to run exits 2.
    std::fs::write(
        dir.join("projects/gamma.md"),
        "---\nstatus: active\n---\n\n# Gamma\n",
    )
    .unwrap();
    let out = kb(&dir, &["check", "--json"]);
    assert_eq!(code(&out), 1);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["violations"][0]["rule"], "fm.required");

    std::fs::write(
        dir.join(".kb/framework.toml"),
        "version = 1\n[kinds.x]\nfile = \"{nope}.md\"\n",
    )
    .unwrap();
    let out = kb(&dir, &["check"]);
    assert_eq!(code(&out), 1);
    assert!(stdout(&out).contains("def.invalid"), "{}", stdout(&out));

    std::fs::remove_file(dir.join(".kb/framework.toml")).unwrap();
    let out = kb(&dir, &["check"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains(".kb/framework.toml not found"));
}

#[test]
fn new_writes_once_and_refuses_to_overwrite() {
    let dir = scratch("new");
    let out = kb(
        &dir,
        &["new", "project", "Learning German", "--date", "2026-11-26"],
    );
    assert_eq!(
        stdout(&out),
        "projects/learning-german.md\n",
        "{}",
        stderr(&out)
    );
    let text = std::fs::read_to_string(dir.join("projects/learning-german.md")).unwrap();
    assert!(text.contains("started: 2026-11-26") && text.contains("# Learning German"));

    let again = kb(&dir, &["new", "project", "Learning German"]);
    assert_eq!(code(&again), 2);
    assert!(stderr(&again).contains("already exists"));
    assert_eq!(
        std::fs::read_to_string(dir.join("projects/learning-german.md")).unwrap(),
        text
    );

    let out = kb(&dir, &["new", "ticket", "Backup check", "--bind", "n=7"]);
    assert_eq!(
        stdout(&out),
        "tickets/kb-7_backup-check/TICKET.md\n",
        "{}",
        stderr(&out)
    );
    let out = kb(
        &dir,
        &[
            "new",
            "ticket",
            "Disk audit",
            "--date",
            "2026-11-26",
            "--set",
            "tags=[ops]",
        ],
    );
    assert_eq!(
        stdout(&out),
        "tickets/2026-11-26_disk-audit/TICKET.md\n",
        "{}",
        stderr(&out)
    );

    // A unique kind returns the existing unit untouched.
    let journal = dir.join("journal/2026/11/2026-11-25.md");
    let before = std::fs::read_to_string(&journal).unwrap();
    let out = kb(&dir, &["new", "journal", "--date", "2026-11-25", "--json"]);
    assert_eq!(json(&out)["existing"], true);
    assert_eq!(std::fs::read_to_string(&journal).unwrap(), before);

    let out = kb(
        &dir,
        &[
            "new",
            "reference",
            "Cron basics",
            "--in",
            "linux",
            "--dry-run",
        ],
    );
    assert!(stdout(&out).contains("# Cron basics"));
    assert!(!dir.join("reference/linux/cron-basics.md").exists());

    let out = kb(
        &dir,
        &[
            "new",
            "session",
            "Kickoff",
            "--path",
            "projects/beta/kickoff.md",
        ],
    );
    assert_eq!(
        stdout(&out),
        "projects/beta/kickoff.md\n",
        "{}",
        stderr(&out)
    );
    assert_eq!(code(&kb(&dir, &["new", "session", "Kickoff"])), 2);
    assert_eq!(code(&kb(&dir, &["new", "nope", "X"])), 2);
    assert_eq!(
        code(&kb(&dir, &["new", "project", "X", "--set", "status=gone"])),
        2
    );
}

#[test]
fn works_without_a_definition() {
    let dir = scratch("no-definition");
    std::fs::remove_dir_all(dir.join(".kb")).unwrap();
    let v = json(&kb(&dir, &["search", "timers", "--json"]));
    assert_eq!(v["hits"][0]["path"], "reference/linux/systemd-timers.md");
    assert!(
        json(&kb(&dir, &["query", "--json"]))["docs"]
            .as_array()
            .unwrap()
            .len()
            >= 9
    );

    for (args, exit) in [
        (&["next"][..], 2),
        (&["new", "project", "X"], 2),
        (&["query", "--kind", "project"], 2),
    ] {
        let out = kb(&dir, args);
        assert_eq!(code(&out), exit, "{args:?}");
        assert!(
            stderr(&out).contains(".kb/framework.toml not found"),
            "{}",
            stderr(&out)
        );
    }
}

#[test]
fn malformed_files_warn_without_content() {
    let dir = scratch("malformed");
    std::fs::write(
        dir.join("projects/bad.md"),
        "---\nstatus: [unclosed\nnote: hunter2-value\n---\n\n# Bad\n",
    )
    .unwrap();
    std::fs::write(dir.join("reference/latin1.md"), b"# Caf\xe9\n").unwrap();
    let out = kb(&dir, &["search", "timers"]);
    assert_eq!(code(&out), 0);
    let err = stderr(&out);
    assert!(err.contains("projects/bad.md:"), "{err}");
    assert!(
        err.contains("reference/latin1.md:1: not valid UTF-8"),
        "{err}"
    );
    assert!(
        !err.contains("hunter2") && !err.contains("unclosed"),
        "{err}"
    );
}

#[test]
fn finds_the_root() {
    let dir = fixture();
    // From a subdirectory: the nearest ancestor with `.kb/`.
    let out = kb_in(
        &dir.join("projects"),
        &["links", "alpha.md", "--out", "--json"],
    );
    assert_eq!(json(&out)["out"].as_array().unwrap().len(), 1);

    let out = Command::new(env!("CARGO_BIN_EXE_sklad"))
        .current_dir("/")
        .env("KB_ROOT", &dir)
        .args(["stats", "--json"])
        .output()
        .unwrap();
    assert_eq!(json(&out)["docs"], 9);

    let out = kb_in(Path::new("/"), &["stats"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("no vault here"));
}

/// `KB_ROOT=/path/to/kb cargo test -p sklad-cli --release --test cli -- --ignored --nocapture`
/// Prints counts and timings only, never paths or content.
#[test]
#[ignore = "reads the real KB at $KB_ROOT"]
fn real_kb_search_and_links() {
    let root = PathBuf::from(std::env::var("KB_ROOT").expect("KB_ROOT"));
    let run = |args: &[&str]| {
        let started = Instant::now();
        let out = Command::new(env!("CARGO_BIN_EXE_sklad"))
            .arg("--root")
            .arg(&root)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(code(&out), 0, "kb {} failed", args[0]);
        (
            serde_json::from_slice::<Value>(&out.stdout).unwrap(),
            started.elapsed(),
        )
    };
    let private = [
        "--not-path",
        "**/*secrets*/**",
        "--not-path",
        "**/artifacts/**",
    ];
    let mut times = Vec::new();
    let mut hits = Value::Null;
    for _ in 0..7 {
        let mut args = vec!["--json", "search", "ssh host keys"];
        args.extend(private);
        let (v, t) = run(&args);
        hits = v["hits"].clone();
        times.push(t);
    }
    times.sort();
    let p50 = times[times.len() / 2];
    let hits = hits.as_array().unwrap();
    println!("search: {} hits, p50 {} ms", hits.len(), p50.as_millis());
    assert!(!hits.is_empty());

    let first = hits[0]["path"].as_str().unwrap().to_owned();
    let (v, t) = run(&["--json", "links", &first]);
    println!(
        "links: {} out, {} in, {} ms",
        v["out"].as_array().unwrap().len(),
        v["in"].as_array().unwrap().len(),
        t.as_millis()
    );
    let (v, _) = run(&["--json", "stats"]);
    println!("stats: {} docs, {} sections", v["docs"], v["sections"]);
    if !cfg!(debug_assertions) {
        assert!(p50.as_millis() < 100, "search p50 {} ms", p50.as_millis());
    }
}

#[test]
fn unresolved_links_are_outgoing_with_a_reason_code() {
    let dir = scratch("unresolved");
    let alpha = dir.join("projects/alpha.md");
    let text = std::fs::read_to_string(&alpha).unwrap();
    std::fs::write(&alpha, format!("{text}\nSee [gone](/reference/gone.md).\n")).unwrap();
    let v = json(&kb(
        &dir,
        &["links", "projects/alpha.md", "--unresolved", "--json"],
    ));
    assert_eq!(v["in"], serde_json::json!([]));
    assert_eq!(v["out"].as_array().unwrap().len(), 1);
    assert_eq!(
        v["out"][0]["target"]["unresolved"],
        serde_json::json!({"code": "not_found", "reason": "nothing at reference/gone.md"})
    );
    let out = kb(&dir, &["links", "projects/alpha.md", "--unresolved"]);
    assert!(!stdout(&out).contains("\nin\n"), "{}", stdout(&out));
}

#[test]
fn related_shows_values_of_tags_only() {
    let dir = scratch("related-privacy");
    for name in ["one", "two"] {
        std::fs::write(
            dir.join(format!("reference/{name}.md")),
            "---\ntags: [shared-tag]\ncontacts: [someone@example.invalid]\n---\n\n# Note\n",
        )
        .unwrap();
    }
    let out = kb(&dir, &["related", "reference/one.md"]);
    let text = stdout(&out);
    assert!(text.contains("shared:tags=shared-tag"), "{text}");
    assert!(text.contains("shared:contacts"), "{text}");
    assert!(!text.contains("example.invalid"), "{text}");
    let out = kb(&dir, &["related", "reference/one.md", "--json"]);
    assert!(!stdout(&out).contains("example.invalid"));
}

#[test]
fn closed_pipe_exits_quietly() {
    for args in [&["search", "alpha"][..], &["search", "alpha", "--json"]] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_sklad"))
            .arg("--root")
            .arg(fixture())
            .args(args)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        drop(child.stdout.take());
        let out = child.wait_with_output().unwrap();
        assert_eq!(code(&out), 0, "{args:?}: {}", stderr(&out));
        assert_eq!(stderr(&out), "", "{args:?}");
    }
}

#[test]
fn new_stays_inside_the_vault_and_resolves_paths_from_the_cwd() {
    let dir = scratch("new-paths");
    let outside = Path::new(env!("CARGO_TARGET_TMPDIR")).join("new-paths-outside");
    let _ = std::fs::remove_dir_all(&outside);
    std::fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("projects/beta/link")).unwrap();
    let out = kb(
        &dir,
        &["new", "session", "S", "--path", "projects/beta/link/x.md"],
    );
    assert_eq!(code(&out), 2, "{}", stdout(&out));
    assert!(
        stderr(&out).contains("outside the vault"),
        "{}",
        stderr(&out)
    );
    assert!(!outside.join("x.md").exists());

    let out = kb_in(
        &dir.join("projects/beta"),
        &["new", "session", "Notes", "--path", "notes.md"],
    );
    assert_eq!(stdout(&out), "projects/beta/notes.md\n", "{}", stderr(&out));
    assert!(dir.join("projects/beta/notes.md").exists());
}
