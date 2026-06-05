use std::path::PathBuf;

use clap::{Parser, Subcommand};
use kbmcp_auth::{Scope, Scopes, TokenStore};
use kbmcp_server::config::Config;
use kbmcp_storage::bootstrap;

#[derive(Parser)]
#[command(name = "kb-mcp", about = "Knowledge-base MCP server CLI")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Initialize a knowledge-base project directory (git repo, required
    /// directories, and .gitignore). Idempotent.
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
}

#[derive(Subcommand)]
enum TokenAction {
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

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let config = Config::load()?;

    match cli.command {
        Commands::Init { path } => cmd_init(path.unwrap_or(config.kb_path))?,
        Commands::Token { action } => {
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
