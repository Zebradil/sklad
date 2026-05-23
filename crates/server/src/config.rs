use std::net::SocketAddr;
use std::path::PathBuf;

use figment::Figment;
use figment::providers::{Env, Format, Serialized, Toml};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub listen: SocketAddr,
    /// Localhost-only Prometheus scrape endpoint. Bind to `127.0.0.1:9090` by
    /// default — only the local Prometheus sidecar (or `curl`) reaches it.
    pub metrics_listen: SocketAddr,
    pub log_format: LogFormat,
    pub auth_db_path: PathBuf,
    pub kb_path: PathBuf,
    pub index_db_path: PathBuf,
    /// IANA TZ identifier used to compute "today" for journal.get_today.
    /// Falls back to UTC if the value cannot be parsed at call time.
    pub journal_tz: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    Json,
    Pretty,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: ([127, 0, 0, 1], 8080).into(),
            metrics_listen: ([127, 0, 0, 1], 9090).into(),
            log_format: LogFormat::Pretty,
            auth_db_path: PathBuf::from("state/auth.sqlite"),
            kb_path: PathBuf::from("../know"),
            index_db_path: PathBuf::from("state/index.sqlite"),
            journal_tz: "UTC".to_owned(),
        }
    }
}

impl Config {
    pub fn load() -> Result<Self, Box<figment::Error>> {
        Ok(Figment::from(Serialized::defaults(Config::default()))
            .merge(Toml::file("kb-mcp.toml"))
            .merge(Env::prefixed("KBMCP_"))
            .extract()?)
    }

    pub fn warn_on_public_bind(&self) {
        if self.listen.ip().is_unspecified() {
            tracing::warn!(
                listen = %self.listen,
                "binding to an unspecified address — ensure network access is \
                 intentional (e.g. inside a container with port mapping)"
            );
        }
    }
}
