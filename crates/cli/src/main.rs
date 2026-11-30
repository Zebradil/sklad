//! `kb`: the local command over the KB (plan 11): retrieval over any vault,
//! and the framework commands when `.kb/framework.toml` exists.

mod commands;
mod filter;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context as _, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use jiff::civil::Date;
use kbmcp_core::{Filter, Vault, Walk};
use kbmcp_framework::{DEFINITION, Framework, Group, LoadError, Scope};
use serde::Serialize;

use crate::filter::BadArgs;

#[derive(Parser)]
#[command(
    name = "kb",
    version,
    about = "Search, query and check a markdown knowledge base"
)]
struct Cli {
    /// The vault root. Default: $KB_ROOT, else the nearest ancestor of the
    /// current directory that holds `.kb/` or `.git`.
    #[arg(long, global = true, visible_alias = "vault", value_name = "DIR")]
    root: Option<PathBuf>,
    /// Print JSON instead of text.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Commands,
}

/// Every subcommand; the server commands join here (plan 11 D4).
#[derive(Subcommand)]
enum Commands {
    /// Ranked section hits for a query.
    Search(SearchArgs),
    /// Documents matching a filter, without ranking.
    Query(QueryArgs),
    /// Outlinks, backlinks and neighbours of a note.
    Links(LinksArgs),
    /// Notes near this one by links and shared frontmatter values.
    Related(RelatedArgs),
    /// Index size and build time.
    Stats,
    /// Active work items, then open tasks by date bucket.
    Next(NextArgs),
    /// Validate the vault against the framework definition.
    Check(CheckArgs),
    /// Create a unit of a kind, or a file from a standalone template.
    New(NewArgs),
    /// The server and its admin commands (`serve`, `init`, `token`,
    /// `share`), configured by `kb-mcp.toml` and `KBMCP_*`, not `--root`.
    #[command(flatten)]
    Server(kbmcp_server::cli::Command),
}

/// Filter flags (plan 13 §5); all of them AND together.
#[derive(Args)]
struct FilterArgs {
    /// Only paths matching this glob (repeatable; any of them).
    #[arg(long, value_name = "GLOB")]
    path: Vec<String>,
    /// Skip paths matching this glob (repeatable).
    #[arg(long, value_name = "GLOB")]
    not_path: Vec<String>,
    /// A frontmatter predicate `KEY OP VALUE`, OP one of eq = in nin != exists
    /// missing lt < lte <= gt > gte >= (repeatable).
    #[arg(long = "where", value_name = "PREDICATE")]
    where_: Vec<String>,
    /// A full filter as JSON.
    #[arg(long, value_name = "JSON")]
    filter: Option<String>,
    /// Only entries of this kind, outside the archive (needs the definition).
    #[arg(long, value_name = "KIND")]
    kind: Option<String>,
    /// Only entries of `--kind` whose state is in this group.
    #[arg(long, requires = "kind")]
    state: Option<StateGroup>,
}

#[derive(Clone, Copy, ValueEnum)]
enum StateGroup {
    Active,
    Inactive,
    Done,
}

#[derive(Args)]
struct SearchArgs {
    /// Query words; every word is optional, more matches rank higher.
    #[arg(required = true)]
    query: Vec<String>,
    #[arg(long, default_value_t = 10)]
    limit: usize,
    /// At most this many hits per document; 0 for no cap.
    #[arg(long, default_value_t = 3)]
    per_doc: usize,
    #[command(flatten)]
    filter: FilterArgs,
}

#[derive(Args)]
struct QueryArgs {
    /// Order by a frontmatter key, `KEY` or `KEY:desc`; default: path.
    #[arg(long, value_name = "KEY[:desc]")]
    sort: Option<String>,
    /// Frontmatter keys to print per document.
    #[arg(long, value_delimiter = ',', value_name = "KEYS")]
    fields: Vec<String>,
    #[arg(long, default_value_t = 100)]
    limit: usize,
    #[command(flatten)]
    filter: FilterArgs,
}

#[derive(Args)]
struct LinksArgs {
    path: String,
    /// Backlinks only.
    #[arg(long = "in")]
    inbound: bool,
    /// Outlinks only.
    #[arg(long = "out")]
    outbound: bool,
    /// Also list documents up to N hops away.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u8).range(0..=3))]
    depth: Option<u8>,
    /// Include external links.
    #[arg(long)]
    external: bool,
    /// Only outlinks that do not resolve (implies --out).
    #[arg(long)]
    unresolved: bool,
}

#[derive(Args)]
struct RelatedArgs {
    path: String,
    #[arg(long, default_value_t = 10)]
    limit: usize,
}

#[derive(Args)]
struct NextArgs {
    /// Also inactive work items and the stale and later buckets.
    #[arg(long)]
    all: bool,
    /// Days ahead that count as upcoming.
    #[arg(long, default_value_t = 7)]
    horizon: i64,
    /// Default: the local date.
    #[arg(long, value_parser = parse_date, value_name = "YYYY-MM-DD")]
    today: Option<Date>,
    /// At most this many tasks.
    #[arg(long)]
    limit: Option<usize>,
    /// Only this file or directory (one project, one ticket).
    #[arg(long = "in", value_name = "PATH")]
    within: Option<String>,
}

#[derive(Args)]
struct CheckArgs {
    /// Report only these files or directories (the rules still see the
    /// whole vault).
    paths: Vec<String>,
    /// Only files changed against HEAD, untracked ones included.
    #[arg(long, conflicts_with = "paths")]
    changed: bool,
    /// Rewrite the generated conventions block in the agents file first.
    #[arg(long)]
    fix: bool,
}

#[derive(Args)]
struct NewArgs {
    /// A kind, or a standalone template.
    name: String,
    title: Option<String>,
    /// Default: the slug of the title.
    #[arg(long)]
    slug: Option<String>,
    /// Default: today.
    #[arg(long, value_parser = parse_date, value_name = "YYYY-MM-DD")]
    date: Option<Date>,
    /// Directory prefix for `{path}` patterns.
    #[arg(long = "in", value_name = "PREFIX")]
    within: Option<String>,
    /// Bind a placeholder, `KEY=VALUE` (repeatable).
    #[arg(long, value_name = "KEY=VALUE")]
    bind: Vec<String>,
    /// Set a frontmatter field, `KEY=VALUE` with VALUE as YAML (repeatable).
    #[arg(long, value_name = "KEY=VALUE")]
    set: Vec<String>,
    /// Where a standalone template goes.
    #[arg(long)]
    path: Option<String>,
    /// Print the content instead of writing it.
    #[arg(long)]
    dry_run: bool,
}

fn parse_date(s: &str) -> Result<Date, String> {
    s.parse().map_err(|e| format!("{e}"))
}

/// The vault for one call: its root and, when present, its definition.
struct Kb {
    root: PathBuf,
    framework: Option<Framework>,
    json: bool,
}

impl Kb {
    fn open(root: Option<PathBuf>, json: bool) -> Result<Self> {
        let root = find_root(root)?;
        let framework =
            if root.join(DEFINITION).exists() {
                Some(Framework::load(&root).map_err(|e| {
                    anyhow::anyhow!("{}\nrun `kb check` for details", load_error(&e))
                })?)
            } else {
                None
            };
        Ok(Self {
            root,
            framework,
            json,
        })
    }

    fn framework(&self) -> Result<&Framework> {
        self.framework
            .as_ref()
            .ok_or_else(|| BadArgs(missing_definition(&self.root)).into())
    }

    /// One walk, with the definition's excludes. Unreadable files and bad
    /// frontmatter are warnings with path and line only.
    fn walk(&self, frontmatter_warnings: bool) -> Walk {
        let exclude = self
            .framework
            .as_ref()
            .map(Framework::exclude)
            .unwrap_or_default();
        let exclude: Vec<&str> = exclude.iter().map(String::as_str).collect();
        let walk = Vault::walk(&self.root, &exclude);
        for e in &walk.errors {
            eprintln!("kb: warning: {e}");
        }
        if frontmatter_warnings {
            for e in walk
                .documents
                .iter()
                .filter_map(|d| d.frontmatter_error.as_ref())
            {
                eprintln!("kb: warning: {}:{}: invalid frontmatter", e.path, e.line);
            }
        }
        walk
    }

    /// A path argument as a vault path. Relative to the current directory
    /// when it exists there, else to the root when it exists there; a new
    /// path is relative to the current directory when that is inside the
    /// vault.
    fn vault_path(&self, arg: &str) -> String {
        let rooted = arg
            .trim_start_matches("./")
            .trim_start_matches('/')
            .to_owned();
        let Ok(cwd) = std::env::current_dir() else {
            return rooted;
        };
        let from_cwd = cwd.join(arg);
        let prefer_cwd = from_cwd.exists() || !self.root.join(&rooted).exists();
        prefer_cwd
            .then(|| self.inside(&from_cwd))
            .flatten()
            .unwrap_or(rooted)
    }

    /// The vault path of `path` once symlinks resolve; `None` when it
    /// leads outside the root. Only the nearest existing ancestor must
    /// exist, and the rest may not climb with `..`.
    fn inside(&self, path: &Path) -> Option<String> {
        let base = path.ancestors().find(|a| a.exists())?;
        let rest = path.strip_prefix(base).ok()?;
        if rest
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return None;
        }
        let full = base.canonicalize().ok()?.join(rest);
        let rel = full.strip_prefix(&self.root).ok()?.to_str()?;
        Some(rel.replace(std::path::MAIN_SEPARATOR, "/"))
    }

    fn filter(&self, args: &FilterArgs) -> Result<Filter> {
        let mut filter = match &args.filter {
            // A struct also deserializes from a JSON array, so require an object.
            Some(json) => serde_json::from_str::<serde_json::Value>(json)
                .ok()
                .filter(serde_json::Value::is_object)
                .ok_or_else(|| BadArgs("--filter: expected a JSON object".to_owned()))
                .and_then(|v| {
                    serde_json::from_value(v).map_err(|e| BadArgs(format!("--filter: {e}")))
                })?,
            None => Filter::default(),
        };
        let flags = Filter {
            path: args.path.clone(),
            not_path: args.not_path.clone(),
            where_: args
                .where_
                .iter()
                .map(|w| filter::parse_where(w).map_err(|e| BadArgs(format!("--where: {e}"))))
                .collect::<Result<_, _>>()?,
            any: Vec::new(),
        };
        filter = filter::and(filter, flags);
        if let Some(kind) = &args.kind {
            let fw = self
                .framework
                .as_ref()
                .ok_or_else(|| BadArgs(format!("--kind: {}", missing_definition(&self.root))))?;
            let def = fw
                .kind(kind)
                .ok_or_else(|| BadArgs(format!("no kind `{kind}` in {DEFINITION}")))?;
            let kind_filter = match args.state {
                None => fw.kind_filter(kind, Scope::Live, false),
                Some(group) => {
                    if def.state.is_none() {
                        bail!(BadArgs(format!("kind `{kind}` has no state")));
                    }
                    let group = match group {
                        StateGroup::Active => Group::Active,
                        StateGroup::Inactive => Group::Inactive,
                        StateGroup::Done => Group::Done,
                    };
                    fw.state_filter(kind, group, Scope::Live)
                }
            };
            // shortcut: kind globs are a superset (dates match any digits);
            // post-filter with `classify` if that ever shows up in results.
            filter = filter::and(filter, kind_filter.context("no filter for the kind")?);
        }
        Ok(filter)
    }

    fn print_json<T: Serialize>(&self, value: &T) -> Result<()> {
        let mut out = std::io::stdout().lock();
        // As an io::Error, a closed pipe exits quietly in `main`.
        serde_json::to_writer(&mut out, value).map_err(std::io::Error::from)?;
        writeln!(out)?;
        Ok(())
    }
}

fn missing_definition(root: &Path) -> String {
    format!(
        "{} not found: this needs a framework definition",
        root.join(DEFINITION).display()
    )
}

fn load_error(e: &LoadError) -> String {
    e.errors
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

fn find_root(arg: Option<PathBuf>) -> Result<PathBuf> {
    let env = std::env::var_os("KB_ROOT").filter(|v| !v.is_empty());
    let root = match arg.or(env.map(PathBuf::from)) {
        Some(root) => root,
        None => {
            let cwd = std::env::current_dir().context("current directory")?;
            cwd.ancestors()
                .find(|d| d.join(".kb").is_dir() || d.join(".git").exists())
                .map(Path::to_path_buf)
                .ok_or_else(|| {
                    BadArgs(
                        "no vault here: no ancestor holds `.kb/` or `.git`; pass --root or set KB_ROOT"
                            .to_owned(),
                    )
                })?
        }
    };
    root.canonicalize()
        .ok()
        .filter(|r| r.is_dir())
        .ok_or_else(|| BadArgs(format!("{}: not a directory", root.display())).into())
}

/// Whether the binary runs under the retired server's name, through the
/// image's `kbmcp-server` link, where it took no arguments.
fn invoked_as_server(argv0: Option<&std::ffi::OsStr>) -> bool {
    argv0
        .and_then(|a| Path::new(a).file_name())
        .is_some_and(|name| name == "kbmcp-server")
}

fn main() -> ExitCode {
    if invoked_as_server(std::env::args_os().next().as_deref()) {
        return server(kbmcp_server::cli::Command::Serve);
    }
    let cli = match Cli::parse() {
        Cli {
            command: Commands::Server(command),
            ..
        } => return server(command),
        cli => cli,
    };
    // `kb check` exits 1 only for violations, so its own failures take 2.
    let failure = if matches!(cli.command, Commands::Check(_)) {
        2
    } else {
        1
    };
    match commands::run(cli) {
        Ok(code) => code,
        Err(e) => {
            let broken_pipe = e
                .chain()
                .filter_map(|c| c.downcast_ref::<std::io::Error>())
                .any(|io| io.kind() == std::io::ErrorKind::BrokenPipe);
            if broken_pipe {
                return ExitCode::SUCCESS;
            }
            eprintln!("kb: {e:#}");
            ExitCode::from(if e.is::<BadArgs>() { 2 } else { failure })
        }
    }
}

fn server(command: kbmcp_server::cli::Command) -> ExitCode {
    let run = tokio::runtime::Runtime::new()
        .map_err(anyhow::Error::from)
        .and_then(|rt| rt.block_on(kbmcp_server::cli::run(command)));
    match run {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("kb: {e:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_old_server_name_means_serve() {
        let is = |a: &str| invoked_as_server(Some(std::ffi::OsStr::new(a)));
        assert!(is("/usr/local/bin/kbmcp-server"));
        assert!(is("kbmcp-server"));
        assert!(!is("/usr/local/bin/kb"));
        assert!(!is("kb-mcp"));
        assert!(!invoked_as_server(None));
    }
}
