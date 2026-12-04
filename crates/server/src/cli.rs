//! The server's subcommands as a library, so a binary can add them to its
//! own command line (plan 11 D4: `sklad serve`, `sklad token`, …).

use std::path::PathBuf;

use clap::Subcommand;
use sklad_auth::{Scope, Scopes, ShareStore, TokenStore};
use sklad_storage::bootstrap;
use sklad_storage::fs::Root;

use crate::config::Config;

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run the web and MCP server
    Serve,
    /// Initialize a knowledge-base project directory (git repo and
    /// .gitignore). Idempotent.
    Init {
        /// KB directory to initialize. Defaults to the configured `kb_path`.
        #[arg(long)]
        path: Option<PathBuf>,
    },
    /// Manage bearer tokens
    Token {
        #[command(subcommand)]
        action: TokenAction,
    },
    /// Manage share links to single KB pages. Break-glass path for when the
    /// MCP surface is unavailable; same registry, same semantics.
    Share {
        #[command(subcommand)]
        action: ShareAction,
    },
}

#[derive(Debug, Subcommand)]
pub enum TokenAction {
    /// Create a new bearer token
    Create {
        /// Human-readable label for the token
        #[arg(long)]
        name: String,
        /// Comma-separated scopes (kb:read, kb:write, kb:admin)
        #[arg(long, value_delimiter = ',')]
        scopes: Vec<String>,
    },
    /// List all tokens (no secrets shown)
    List,
    /// Revoke a token by ID
    Revoke {
        /// Token ID (the 8-character prefix)
        id: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum ShareAction {
    /// Mint a share link for one page
    Create {
        /// Vault path of the page, with or without `.md`. Omit to pick the
        /// page from an interactive list.
        path: Option<String>,
        /// Free-text note recorded with the link (who it went to and why)
        #[arg(long)]
        label: Option<String>,
    },
    /// List share links
    List {
        /// Include revoked links
        #[arg(long)]
        include_revoked: bool,
    },
    /// Revoke a link by ID
    Revoke {
        /// Link ID
        id: String,
    },
}

/// Runs one subcommand with the configuration from `sklad.toml` and the
/// `SKLAD_*` environment.
pub async fn run(command: Command) -> anyhow::Result<()> {
    let config = Config::load()?;

    match command {
        Command::Serve => crate::serve::run(config).await?,
        Command::Init { path } => cmd_init(path.unwrap_or(config.kb_path))?,
        Command::Token { action } => {
            // Only token operations need the auth database.
            let store = TokenStore::open(&config.auth_db_path)
                .await
                .map_err(anyhow::Error::from)?;
            store.migrate().await.map_err(anyhow::Error::from)?;
            match action {
                TokenAction::Create { name, scopes } => cmd_create(&store, &name, &scopes).await?,
                TokenAction::List => cmd_list(&store).await?,
                TokenAction::Revoke { id } => cmd_revoke(&store, &id).await?,
            }
        }
        Command::Share { action } => {
            let store = ShareStore::open(&config.auth_db_path)
                .await
                .map_err(anyhow::Error::from)?;
            store.migrate().await.map_err(anyhow::Error::from)?;
            match action {
                ShareAction::Create { path, label } => {
                    let root = Root::new(config.kb_path.clone())?;
                    let path = match path {
                        Some(path) => path,
                        None => pick_page(&root)?,
                    };
                    cmd_share_create(
                        &store,
                        &root,
                        &path,
                        label.as_deref(),
                        &config.web.public_base_url,
                    )
                    .await?;
                }
                ShareAction::List { include_revoked } => {
                    cmd_share_list(&store, include_revoked, &config.web.public_base_url).await?;
                }
                ShareAction::Revoke { id } => cmd_share_revoke(&store, &id).await?,
            }
        }
    }

    Ok(())
}

fn cmd_init(path: PathBuf) -> anyhow::Result<()> {
    // Ensure the directory exists before bootstrapping into it.
    std::fs::create_dir_all(&path)?;
    let actions = bootstrap::init(&path).map_err(anyhow::Error::from)?;
    if actions.is_empty() {
        println!("Already initialized: {}", path.display());
    } else {
        println!("Initialized KB project at {}:", path.display());
        for action in actions {
            println!("  - {action}");
        }
    }
    Ok(())
}

async fn cmd_create(store: &TokenStore, name: &str, scope_strs: &[String]) -> anyhow::Result<()> {
    let scopes: Vec<Scope> = scope_strs
        .iter()
        .map(|s| {
            s.trim()
                .parse::<Scope>()
                .map_err(|e| anyhow::anyhow!("{e}"))
        })
        .collect::<Result<_, _>>()?;

    if scopes.is_empty() {
        anyhow::bail!("at least one scope is required (kb:read, kb:write, kb:admin)");
    }

    let issued = store
        .issue(name, Scopes::new(scopes))
        .await
        .map_err(anyhow::Error::from)?;

    println!("Token created successfully.\n");
    println!("  ID:     {}", issued.id);
    println!("  Name:   {}", issued.name);
    println!("  Scopes: {}", issued.scopes);
    println!();
    println!("  Secret: {}", issued.plaintext);
    println!();
    println!("Save this secret now — it will not be shown again.");

    Ok(())
}

async fn cmd_list(store: &TokenStore) -> anyhow::Result<()> {
    let tokens = store.list().await.map_err(anyhow::Error::from)?;

    if tokens.is_empty() {
        println!("No tokens found.");
        return Ok(());
    }

    println!(
        "{:<10} {:<24} {:<20} {:<20} {:<20} STATUS",
        "ID", "NAME", "SCOPES", "CREATED", "LAST USED"
    );

    for t in &tokens {
        let status = if t.revoked_at.is_some() {
            "revoked"
        } else {
            "active"
        };
        let last_used = t
            .last_used_at
            .map(format_unix)
            .unwrap_or_else(|| "never".into());
        println!(
            "{:<10} {:<24} {:<20} {:<20} {:<20} {}",
            t.id,
            truncate(&t.name, 22),
            truncate(&t.scopes, 18),
            format_unix(t.created_at),
            last_used,
            status,
        );
    }

    Ok(())
}

async fn cmd_revoke(store: &TokenStore, id: &str) -> anyhow::Result<()> {
    let revoked = store.revoke(id).await.map_err(anyhow::Error::from)?;
    if revoked {
        println!("Token {id} revoked.");
    } else {
        println!("Token {id} not found or already revoked.");
    }
    Ok(())
}

async fn cmd_share_create(
    store: &ShareStore,
    root: &Root,
    path: &str,
    label: Option<&str>,
    base_url: &str,
) -> anyhow::Result<()> {
    let vault_path = root
        .resolve_markdown(path)
        .filter(|p| pages(root.path()).is_ok_and(|all| all.contains(p)))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "no shareable Markdown page at `{path}` inside {}",
                root.path().display()
            )
        })?;

    let record = store
        .issue(&vault_path, label)
        .await
        .map_err(anyhow::Error::from)?;

    println!("Share link created.\n");
    println!("  ID:    {}", record.id);
    println!("  Page:  {}", record.path);
    if let Some(label) = &record.label {
        println!("  Label: {label}");
    }
    println!();
    println!("  URL:   {}", share_url(&record, base_url));
    Ok(())
}

/// Fuzzy-select one page of the vault on the terminal.
fn pick_page(root: &Root) -> anyhow::Result<String> {
    use std::io::IsTerminal;

    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        anyhow::bail!(
            "no page path given and no terminal to pick one; pass the path as an argument"
        );
    }
    let pages = pages(root.path())?;
    if pages.is_empty() {
        anyhow::bail!("no Markdown pages inside {}", root.path().display());
    }
    let chosen = dialoguer::FuzzySelect::new()
        .with_prompt("Page to share")
        .items(&pages)
        .max_length(15)
        .interact_opt()?
        .ok_or_else(|| anyhow::anyhow!("no page selected"))?;
    Ok(pages[chosen].clone())
}

/// The vault's markdown pages the definition lets every component read:
/// its excludes keep private files out of share links (ADR 0002 §9).
fn pages(root: &std::path::Path) -> anyhow::Result<Vec<String>> {
    let framework = sklad_framework::Framework::load(root)?;
    let exclude = framework.exclude();
    let exclude: Vec<&str> = exclude.iter().map(String::as_str).collect();
    Ok(sklad_core::Vault::walk(root, &exclude)
        .documents
        .into_iter()
        .map(|d| d.path)
        .collect())
}

async fn cmd_share_list(
    store: &ShareStore,
    include_revoked: bool,
    base_url: &str,
) -> anyhow::Result<()> {
    let links = store
        .list(!include_revoked)
        .await
        .map_err(anyhow::Error::from)?;

    if links.is_empty() {
        println!("No share links found.");
        return Ok(());
    }

    println!(
        "{:<24} {:<34} {:<20} {:<20} {:<20} STATUS",
        "ID", "PAGE", "LABEL", "CREATED", "LAST USED"
    );

    for link in &links {
        let status = if link.revoked_at.is_some() {
            "revoked"
        } else {
            "active"
        };
        let last_used = link
            .last_used_at
            .map(format_unix)
            .unwrap_or_else(|| "never".into());
        println!(
            "{:<24} {:<34} {:<20} {:<20} {:<20} {}",
            link.id,
            truncate(&link.path, 32),
            truncate(link.label.as_deref().unwrap_or("-"), 18),
            format_unix(link.created_at),
            last_used,
            status,
        );
    }

    println!();
    for link in links.iter().filter(|l| l.revoked_at.is_none()) {
        println!("{}", share_url(link, base_url));
    }

    Ok(())
}

async fn cmd_share_revoke(store: &ShareStore, id: &str) -> anyhow::Result<()> {
    let revoked = store.revoke(id).await.map_err(anyhow::Error::from)?;
    if revoked {
        println!("Share link {id} revoked.");
    } else {
        println!("Share link {id} not found or already revoked.");
    }
    Ok(())
}

/// Full link URL, or a bare path plus a nudge when `web.public_base_url` is
/// unset — the server cannot infer its own external hostname.
fn share_url(record: &sklad_auth::ShareRecord, base_url: &str) -> String {
    if base_url.trim().is_empty() {
        format!(
            "/s/{}   (set web.public_base_url to get a full URL)",
            record.id
        )
    } else {
        record.url(base_url)
    }
}

fn format_unix(ts: i64) -> String {
    use std::time::{Duration, UNIX_EPOCH};

    let Some(secs) = u64::try_from(ts).ok() else {
        return format!("<invalid: {ts}>");
    };
    let Some(dt) = UNIX_EPOCH.checked_add(Duration::from_secs(secs)) else {
        return format!("<invalid: {ts}>");
    };
    let datetime: chrono_free_format::Timestamp = dt.into();
    datetime.to_string()
}

mod chrono_free_format {
    use std::fmt;
    use std::time::SystemTime;

    pub struct Timestamp(SystemTime);

    impl From<SystemTime> for Timestamp {
        fn from(t: SystemTime) -> Self {
            Self(t)
        }
    }

    impl fmt::Display for Timestamp {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            let d = self
                .0
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            let secs = d.as_secs();
            let days = secs / 86400;
            let time_secs = secs % 86400;
            let hours = time_secs / 3600;
            let minutes = (time_secs % 3600) / 60;

            // Days since epoch to Y-M-D (simplified, no leap second concerns)
            let (y, m, d) = days_to_ymd(days);
            write!(f, "{y:04}-{m:02}-{d:02} {hours:02}:{minutes:02}")
        }
    }

    fn days_to_ymd(mut days: u64) -> (u64, u64, u64) {
        // Algorithm from http://howardhinnant.github.io/date_algorithms.html
        days += 719_468;
        let era = days / 146_097;
        let doe = days - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = if m <= 2 { y + 1 } else { y };
        (y, m, d)
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        let end = s
            .char_indices()
            .nth(max - 1)
            .map(|(i, _)| i)
            .unwrap_or(s.len());
        format!("{}…", &s[..end])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excluded_pages_are_not_shareable() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join(".kb")).unwrap();
        std::fs::create_dir_all(root.join("private")).unwrap();
        std::fs::write(
            root.join(".kb/framework.toml"),
            "version = 1\n[vault]\nexclude = [\"private/**\"]\n",
        )
        .unwrap();
        std::fs::write(root.join("note.md"), "# Note\n").unwrap();
        std::fs::write(root.join("private/secret.md"), "# Private\n").unwrap();
        assert_eq!(pages(root).unwrap(), ["note.md"]);
    }

    #[tokio::test]
    async fn share_create_refuses_an_excluded_page() {
        let dir = tempfile::tempdir().unwrap();
        let kb = dir.path().join("kb");
        std::fs::create_dir_all(kb.join(".kb")).unwrap();
        std::fs::create_dir_all(kb.join("private")).unwrap();
        std::fs::write(
            kb.join(".kb/framework.toml"),
            "version = 1\n[vault]\nexclude = [\"private/**\"]\n",
        )
        .unwrap();
        std::fs::write(kb.join("note.md"), "# Note\n").unwrap();
        std::fs::write(kb.join("private/secret.md"), "# Private\n").unwrap();
        let store = ShareStore::open(&dir.path().join("auth.sqlite"))
            .await
            .unwrap();
        store.migrate().await.unwrap();
        let root = Root::new(kb).unwrap();
        let base = "https://kb.example.com";
        assert!(
            cmd_share_create(&store, &root, "private/secret.md", None, base)
                .await
                .is_err()
        );
        cmd_share_create(&store, &root, "note.md", None, base)
            .await
            .unwrap();
    }
}
