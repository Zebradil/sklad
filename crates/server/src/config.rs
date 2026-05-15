use std::net::SocketAddr;
use std::path::PathBuf;

use figment::Figment;
use figment::providers::{Env, Format, Serialized, Toml};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub listen: SocketAddr,
    pub log_format: LogFormat,
    pub auth_db_path: PathBuf,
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
            log_format: LogFormat::Pretty,
            auth_db_path: PathBuf::from("state/auth.sqlite"),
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

    pub fn refuse_public_bind(&self) -> anyhow::Result<()> {
        let ip = self.listen.ip();
        if ip.is_unspecified() {
            anyhow::bail!(
                "Binding to {ip} is not allowed in this build. \
                 Use 127.0.0.1 or ::1 for local development."
            );
        }
        Ok(())
    }
}
