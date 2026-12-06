//! One function per subcommand: walk once, build what the command needs,
//! print text or JSON.

use std::io::{ErrorKind, Write as _};
use std::process::{Command, ExitCode};

use anstyle::{AnsiColor, Style};
use anyhow::{Context as _, Result};
use serde_json::{Map, Value, json};
use sklad_core::{LinkKind, Unresolved};
use sklad_framework::{Bucket, Framework, NewOptions, NextOptions, Severity, Violation};
use sklad_retrieval::{Direction, Index, SearchQuery, SortKey};

use crate::filter::BadArgs;
use crate::{
    CheckArgs, Cli, Commands, Kb, LinksArgs, NewArgs, NextArgs, QueryArgs, RelatedArgs, SearchArgs,
};

const SNIPPET_CHARS: usize = 100;

pub fn run(cli: Cli) -> Result<ExitCode> {
    if let Commands::Check(args) = cli.command {
        return check(cli.root, cli.json, &args);
    }
    let kb = Kb::open(cli.root, cli.json)?;
    match cli.command {
        Commands::Search(args) => search(&kb, &args),
        Commands::Query(args) => query(&kb, &args),
        Commands::Links(args) => links(&kb, &args),
        Commands::Related(args) => related(&kb, &args),
        Commands::Stats => stats(&kb),
        Commands::Next(args) => next(&kb, &args),
        Commands::New(args) => new(&kb, &args),
        Commands::Check(_) => unreachable!("handled above"),
        Commands::Server(_) => unreachable!("handled in main"),
    }?;
    Ok(ExitCode::SUCCESS)
}

fn index(kb: &Kb) -> Index {
    let walk = kb.walk(true);
    let files = walk.index();
    Index::build(walk.documents, &files)
}

/// Retrieval errors name a bad glob, filter value or path: all arguments.
fn bad_args(e: sklad_retrieval::Error) -> anyhow::Error {
    BadArgs(e.to_string()).into()
}

fn search(kb: &Kb, args: &SearchArgs) -> Result<()> {
    let query = SearchQuery {
        text: args.query.join(" "),
        filter: kb.filter(&args.filter)?,
        limit: args.limit,
        per_doc: (args.per_doc > 0).then_some(args.per_doc),
    };
    let mut hits = index(kb).search(&query).map_err(bad_args)?;
    if kb.json {
        // Full precision adds bytes and no ranking information (R11: 10 hits in 4 KB).
        for h in &mut hits {
            h.score = (h.score * 1000.0).round() / 1000.0;
        }
        // Lexical only until embeddings ship (plan 13 decision 1).
        return kb.print_json(&json!({"query": query.text, "semantic": "off", "hits": hits}));
    }
    let mut out = std::io::stdout().lock();
    for h in &hits {
        let trail = if h.heading.is_empty() {
            h.title.clone()
        } else {
            h.heading.join(" > ")
        };
        writeln!(
            out,
            "{}:{}-{}  {trail}  {}",
            h.path,
            h.lines.0,
            h.lines.1,
            short(&h.snippet, SNIPPET_CHARS)
        )?;
    }
    Ok(())
}

fn short(text: &str, max: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= max {
        return text;
    }
    // One column goes to the ellipsis.
    let cut = text
        .char_indices()
        .nth(max.saturating_sub(1))
        .map_or(0, |(i, _)| i);
    format!("{}…", &text[..cut])
}

fn query(kb: &Kb, args: &QueryArgs) -> Result<()> {
    let filter = kb.filter(&args.filter)?;
    let sort = args.sort.as_deref().map(parse_sort).transpose()?;
    let rows = index(kb)
        .query(&filter, sort.as_ref(), Some(args.limit))
        .map_err(bad_args)?;
    // Only the keys asked for: frontmatter may hold values nobody wants echoed.
    let fields = |fm: &Map<String, Value>| -> Map<String, Value> {
        args.fields
            .iter()
            .map(|k| (k.clone(), fm.get(k).cloned().unwrap_or(Value::Null)))
            .collect()
    };
    if kb.json {
        let docs: Vec<Value> = rows
            .iter()
            .map(|r| json!({"path": r.path, "title": r.title, "fields": fields(&r.frontmatter)}))
            .collect();
        return kb.print_json(&json!({ "docs": docs }));
    }
    let mut out = std::io::stdout().lock();
    for r in &rows {
        write!(out, "{}  {}", r.path, r.title)?;
        for (k, v) in fields(&r.frontmatter) {
            match v {
                Value::String(s) => write!(out, "  {k}={s}")?,
                v => write!(out, "  {k}={v}")?,
            }
        }
        writeln!(out)?;
    }
    Ok(())
}

fn parse_sort(s: &str) -> Result<SortKey> {
    let (key, desc) = match s.split_once(':') {
        None => (s, false),
        Some((key, "asc")) => (key, false),
        Some((key, "desc")) => (key, true),
        Some(_) => anyhow::bail!(BadArgs(format!(
            "--sort {s}: expected KEY, KEY:asc or KEY:desc"
        ))),
    };
    if key.is_empty() {
        anyhow::bail!(BadArgs(format!("--sort {s}: missing KEY")));
    }
    Ok(SortKey {
        key: key.to_owned(),
        desc,
    })
}

fn links(kb: &Kb, args: &LinksArgs) -> Result<()> {
    let path = kb.vault_path(&args.path);
    let direction = match (args.inbound, args.outbound || args.unresolved) {
        (true, false) => Direction::In,
        (false, true) => Direction::Out,
        _ => Direction::Both,
    };
    let mut result = index(kb)
        .links(&path, direction, args.depth.unwrap_or(0).into())
        .map_err(bad_args)?;
    result.out.retain(|l| {
        if l.kind == LinkKind::External {
            args.external
        } else {
            !args.unresolved || l.target.is_err()
        }
    });
    if kb.json {
        let mut v = serde_json::to_value(&result)?;
        if let Some(list) = v["out"].as_array_mut() {
            for (j, l) in list.iter_mut().zip(&result.out) {
                if let Err(e) = &l.target {
                    j["target"]["unresolved"] =
                        json!({"code": unresolved_code(e), "reason": e.to_string()});
                }
            }
        }
        return kb.print_json(&v);
    }
    let mut out = std::io::stdout().lock();
    if !result.out.is_empty() {
        writeln!(out, "out")?;
    }
    for l in &result.out {
        match &l.target {
            Ok(r) => match &r.anchor {
                Some(a) => writeln!(out, "  {path}:{}  -> {}#{a}", l.line, r.path)?,
                None => writeln!(out, "  {path}:{}  -> {}", l.line, r.path)?,
            },
            Err(Unresolved::External) => writeln!(out, "  {path}:{}  -> {}", l.line, l.raw)?,
            Err(e) => writeln!(out, "  {path}:{}  -> {}  (unresolved: {e})", l.line, l.raw)?,
        }
    }
    if !result.inbound.is_empty() {
        writeln!(out, "in")?;
    }
    for l in &result.inbound {
        let trail = if l.heading.is_empty() {
            l.title.clone()
        } else {
            l.heading.join(" > ")
        };
        writeln!(out, "  {}:{}  {trail}", l.path, l.line)?;
    }
    if !result.neighbours.is_empty() {
        writeln!(out, "neighbours")?;
    }
    for n in &result.neighbours {
        writeln!(out, "  {}  {}", n.distance, n.path)?;
    }
    Ok(())
}

fn unresolved_code(e: &Unresolved) -> &'static str {
    match e {
        Unresolved::External => "external",
        Unresolved::NotFound(_) => "not_found",
        Unresolved::EscapesRoot => "escapes_root",
        Unresolved::Ambiguous(_) => "ambiguous",
    }
}

fn related(kb: &Kb, args: &RelatedArgs) -> Result<()> {
    let path = kb.vault_path(&args.path);
    let hits = index(kb).related(&path, args.limit).map_err(bad_args)?;
    if kb.json {
        return kb.print_json(&json!({ "related": hits }));
    }
    let mut out = std::io::stdout().lock();
    for h in &hits {
        writeln!(out, "{}  {}  ({})", h.path, h.title, h.reasons.join(", "))?;
    }
    Ok(())
}

fn stats(kb: &Kb) -> Result<()> {
    let s = index(kb).stats();
    let build_ms = s.build.as_secs_f64() * 1000.0;
    if kb.json {
        return kb.print_json(&json!({
            "docs": s.docs, "sections": s.sections, "terms": s.terms,
            "links": s.links, "unresolved": s.unresolved, "build_ms": build_ms,
        }));
    }
    println!(
        "docs {}\nsections {}\nterms {}\nlinks {}\nunresolved {}\nbuild {build_ms:.1} ms",
        s.docs, s.sections, s.terms, s.links, s.unresolved
    );
    Ok(())
}

fn next(kb: &Kb, args: &NextArgs) -> Result<()> {
    let fw = kb.framework()?;
    let today = args
        .today
        .unwrap_or_else(|| jiff::ZonedDateTime::now().date());
    let opts = NextOptions {
        all: args.all,
        horizon: args.horizon,
        limit: args.limit,
        within: args.within.as_deref().map(|w| kb.vault_path(w)),
        ..NextOptions::default()
    };
    let walk = kb.walk(true);
    let next = fw.next(&walk.documents, today, &opts);
    if kb.json {
        return kb.print_json(&next);
    }
    // anstream drops the styles when stdout is not a terminal or NO_COLOR is set.
    let mut out = anstream::stdout().lock();
    let cols = terminal_cols();
    let bold = Style::new().bold();
    let dim = Style::new().dimmed();
    if !next.tickets.is_empty() {
        writeln!(out, "{bold}Tickets{bold:#}")?;
        let state_w = width(next.tickets.iter().map(|t| t.state.as_str()));
        let title_w = width(next.tickets.iter().map(|t| t.title.as_str()));
        for t in &next.tickets {
            // A directory unit shows as its directory (plan 12 §3).
            let unit = match fw.classify(&t.path) {
                Some(c) if c.unit_path != t.path => format!("{}/", c.unit_path),
                _ => t.path.clone(),
            };
            let s = state_style(&t.state);
            writeln!(
                out,
                "  {s}{:state_w$}{s:#}  {bold}{:title_w$}{bold:#}  {dim}{unit}{dim:#}",
                t.state, t.title
            )?;
            if let Some(action) = &t.next_action {
                let room = cols.map_or(SNIPPET_CHARS, |c| c.saturating_sub(state_w + 10).max(20));
                let action = short(action, room);
                writeln!(out, "  {:state_w$}  {dim}next:{dim:#} {action}", "")?;
            }
        }
    }
    writeln!(out, "{bold}Tasks · {}{bold:#}", next.today)?;
    let bucket = |b: &sklad_framework::Bucket| -> String {
        serde_json::to_value(b)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default()
    };
    let dates: Vec<String> = next
        .tasks
        .iter()
        .map(|t| {
            t.task
                .due
                .or(t.task.scheduled)
                .map_or_else(String::new, |d| d.to_string())
        })
        .collect();
    let locations: Vec<String> = next
        .tasks
        .iter()
        .map(|t| format!("{}:{}", t.task.path, t.task.line))
        .collect();
    let date_w = width(dates.iter().map(String::as_str));
    let prio_w = width(
        next.tasks
            .iter()
            .map(|t| t.task.priority.as_deref().unwrap_or("")),
    );
    let loc_w = width(locations.iter().map(String::as_str));
    let mut text_w = width(next.tasks.iter().map(|t| t.task.text.as_str()));
    if let Some(cols) = cols {
        // Six for the indent and the gap after the text; two per present column.
        let fixed = 6
            + loc_w
            + [date_w, prio_w]
                .iter()
                .filter(|&&w| w > 0)
                .map(|w| w + 2)
                .sum::<usize>();
        text_w = text_w.min(cols.saturating_sub(fixed).max(20));
    }
    let mut current = None;
    for ((t, date), loc) in next.tasks.iter().zip(&dates).zip(&locations) {
        if current != Some(t.bucket) {
            current = Some(t.bucket);
            let s = bucket_style(t.bucket);
            writeln!(out, "  {s}{}{s:#}", bucket(&t.bucket))?;
        }
        write!(out, "    ")?;
        if date_w > 0 {
            let s = if t.bucket == Bucket::Overdue {
                bucket_style(Bucket::Overdue)
            } else {
                Style::new()
            };
            write!(out, "{s}{date:date_w$}{s:#}  ")?;
        }
        let prio = t.task.priority.as_deref().unwrap_or("");
        if prio_w > 0 {
            let s = priority_style(prio);
            write!(out, "{s}{prio:prio_w$}{s:#}  ")?;
        }
        let text = short(&t.task.text, text_w);
        writeln!(out, "{text:text_w$}  {dim}{loc}{dim:#}")?;
    }
    if !next.hidden.is_empty() {
        let counts: Vec<String> = next
            .hidden
            .iter()
            .map(|(b, n)| format!("{n} {}", bucket(b)))
            .collect();
        writeln!(
            out,
            "  {dim}+ {}  (sklad next --all){dim:#}",
            counts.join(", ")
        )?;
    }
    Ok(())
}

/// Columns of the terminal on stdout; `None` when piped, so nothing is cut.
fn terminal_cols() -> Option<usize> {
    terminal_size::terminal_size_of(std::io::stdout()).map(|(w, _)| usize::from(w.0))
}

fn state_style(state: &str) -> Style {
    // The definition names the states; these are the shipped ones.
    match state {
        "in-progress" => AnsiColor::Yellow.on_default().bold(),
        "ready" => AnsiColor::Green.on_default(),
        "blocked" => AnsiColor::Red.on_default(),
        _ => Style::new().dimmed(),
    }
}

fn bucket_style(b: Bucket) -> Style {
    match b {
        Bucket::Overdue => AnsiColor::Red.on_default().bold(),
        Bucket::Today => AnsiColor::Yellow.on_default().bold(),
        Bucket::InProgress => AnsiColor::Cyan.on_default().bold(),
        Bucket::Upcoming => AnsiColor::Blue.on_default().bold(),
        Bucket::Priority => AnsiColor::Magenta.on_default().bold(),
        Bucket::Stale | Bucket::Later => Style::new().dimmed(),
    }
}

fn priority_style(p: &str) -> Style {
    match p {
        "highest" => AnsiColor::Red.on_default().bold(),
        "high" => AnsiColor::Red.on_default(),
        "medium" => AnsiColor::Yellow.on_default(),
        _ => Style::new().dimmed(),
    }
}

fn width<'a>(items: impl Iterator<Item = &'a str>) -> usize {
    items.map(|s| s.chars().count()).max().unwrap_or(0)
}

fn check(root: Option<std::path::PathBuf>, json: bool, args: &CheckArgs) -> Result<ExitCode> {
    let root = crate::find_root(root)?;
    if !root.join(sklad_framework::DEFINITION).exists() {
        anyhow::bail!(crate::missing_definition(&root));
    }
    let (framework, mut violations) = match Framework::load(&root) {
        Ok(fw) => (Some(fw), Vec::new()),
        Err(e) => (None, e.errors.iter().map(Violation::from).collect()),
    };
    let kb = Kb {
        root,
        framework,
        json,
    };
    let scope: Option<Vec<String>> = if args.changed {
        Some(changed(&kb)?)
    } else if args.paths.is_empty() {
        None
    } else {
        let paths: Vec<String> = args.paths.iter().map(|p| kb.vault_path(p)).collect();
        if let Some(p) = paths.iter().find(|p| !kb.root.join(p).exists()) {
            anyhow::bail!(BadArgs(format!(
                "{p}: no such file or directory in the vault"
            )));
        }
        Some(paths)
    };
    if let Some(fw) = &kb.framework {
        if args.fix {
            fix_conventions(&kb, fw)?;
        }
        let walk = kb.walk(false);
        violations = fw.check(&walk.documents, &walk.files);
        if let Some(scope) = scope {
            violations.retain(|v| {
                scope.iter().any(|p| {
                    let p = p.trim_end_matches('/');
                    p.is_empty() || v.path == p || v.path.starts_with(&format!("{p}/"))
                })
            });
        }
    }
    if kb.json {
        kb.print_json(&json!({ "violations": violations }))?;
    } else {
        let mut out = std::io::stdout().lock();
        for v in &violations {
            writeln!(out, "{v}")?;
        }
    }
    let failed = violations.iter().any(|v| v.severity == Severity::Error);
    Ok(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

/// Rewrites only the generated block of the agents file (plan 12 O2).
fn fix_conventions(kb: &Kb, fw: &Framework) -> Result<()> {
    let Some(name) = fw.agents_file() else {
        return Ok(());
    };
    let file = kb.root.join(name);
    let old = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| file.display().to_string()),
    };
    let new = fw
        .fix_conventions_block(&old)
        .map_err(|e| anyhow::anyhow!("{name}:{}: {e}", e.line))?;
    if new != old {
        std::fs::write(&file, new).with_context(|| file.display().to_string())?;
        eprintln!("sklad: updated the conventions block in {name}");
    }
    Ok(())
}

/// Vault paths changed in the working tree or index against HEAD, plus
/// untracked files.
fn changed(kb: &Kb) -> Result<Vec<String>> {
    let git = |args: &[&str]| -> Result<Vec<String>> {
        let out = Command::new("git")
            .arg("-C")
            .arg(&kb.root)
            .args(args)
            .output()
            .context("running git")?;
        if !out.status.success() {
            anyhow::bail!(
                "git {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout)
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .collect())
    };
    let mut paths = git(&["diff", "--name-only", "--relative", "-z", "HEAD"])?;
    paths.extend(git(&["ls-files", "-z", "--others", "--exclude-standard"])?);
    Ok(paths)
}

fn new(kb: &Kb, args: &NewArgs) -> Result<()> {
    let fw = kb.framework()?;
    let kv = |flag: &str, s: &str| -> Result<(String, String)> {
        s.split_once('=')
            .filter(|(k, _)| !k.is_empty())
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .ok_or_else(|| BadArgs(format!("{flag} {s}: expected KEY=VALUE")).into())
    };
    let mut bind = sklad_framework::Bindings::new();
    for b in &args.bind {
        let (k, v) = kv("--bind", b)?;
        bind.insert(k, v);
    }
    if let Some(slug) = &args.slug {
        bind.insert("slug".to_owned(), slug.clone());
    }
    if let Some(prefix) = &args.within {
        bind.insert("path".to_owned(), prefix.clone());
    }
    let mut set = Vec::new();
    for s in &args.set {
        let (k, v) = kv("--set", s)?;
        let value = serde_norway::from_str(&v).map_err(|e| BadArgs(format!("--set {k}: {e}")))?;
        set.push((k, value));
    }
    let now = jiff::ZonedDateTime::now();
    let now = match args.date {
        Some(d) => d
            .to_datetime(now.time())
            .to_zoned_datetime(now.time_zone().clone())?,
        None => now,
    };
    let opts = NewOptions {
        now,
        bind,
        set,
        path: args.path.as_deref().map(|p| kb.vault_path(p)),
    };
    let walk = kb.walk(false);
    let title = args.title.as_deref().unwrap_or("");
    let file = fw
        .new_unit(&args.name, title, &opts, &walk.files)
        .map_err(|e| BadArgs(e.to_string()))?;
    if !file.existing && !args.dry_run {
        let target = kb.root.join(&file.path);
        // A symlinked directory must not carry the write out of the vault.
        if kb.inside(&target).is_none() {
            anyhow::bail!(BadArgs(format!("{}: leads outside the vault", file.path)));
        }
        if let Some(dir) = target.parent() {
            std::fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
        }
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .with_context(|| format!("{}: refusing to overwrite", file.path))?;
        f.write_all(file.content.as_bytes())
            .with_context(|| file.path.clone())?;
    }
    if kb.json {
        return kb.print_json(&file);
    }
    if args.dry_run && !file.existing {
        print!("{}", file.content);
    } else {
        println!("{}", file.path);
    }
    Ok(())
}
