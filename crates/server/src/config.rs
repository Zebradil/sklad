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

    /// Run the filesystem watcher that reindexes on out-of-band file changes.
    /// On (`true`) by default. Safe to disable when this process has exclusive
    /// ownership of the KB directory (e.g. a single-replica container with no
    /// external writer): the write path already updates the index inline and
    /// startup runs a full reindex, so the watcher only earns its keep when
    /// something edits the files behind the server's back. Disabling it avoids
    /// the recursive inotify watch and its per-event wakeups entirely.
    #[serde(default = "default_watch")]
    pub watch: bool,

    /// Sub-plan 09 — git auto-push after every commit. Off by default; on
    /// when deployed behind the public OAuth endpoint so each Claude.ai
    /// write reaches the off-site mirror within seconds.
    #[serde(default)]
    pub git: GitConfig,

    /// Sub-plan 09 — OAuth 2.1 Resource-Server settings. When `oauth.enabled`
    /// is `true` the auth layer dispatches JWTs to the configured JWKS;
    /// bearer tokens (`kbsk_…`) keep flowing through the existing store.
    #[serde(default)]
    pub oauth: OauthSettings,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    Json,
    Pretty,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitConfig {
    /// Push to `remote/branch` after every successful commit. Failures are
    /// logged at WARN and surfaced via `kb.health.kb_repo_unpushed_commits`;
    /// the pipeline never retries inline.
    pub auto_push: bool,
    pub remote: String,
    pub branch: String,
}

impl Default for GitConfig {
    fn default() -> Self {
        Self {
            auto_push: true,
            remote: "origin".to_owned(),
            branch: "main".to_owned(),
        }
    }
}

/// Default for [`Config::watch`] — the watcher runs unless explicitly disabled.
fn default_watch() -> bool {
    true
}

/// Hard ceiling on `oauth.jwks_refresh_seconds`. 24h is the longest any
/// sane AS rotation SLA tolerates.
pub const JWKS_REFRESH_MAX: u64 = 24 * 60 * 60;
/// Floor on `oauth.jwks_refresh_seconds`. 60s prevents an operator from
/// configuring effectively-unbounded fetches under traffic.
pub const JWKS_REFRESH_MIN: u64 = 60;
/// Default `oauth.jwks_refresh_seconds`. Compile-time pinned inside the
/// valid range so a future default-bump can't silently drift outside it
/// and only fail at deploy.
pub const JWKS_REFRESH_DEFAULT: u64 = 900;
const _: () = assert!(
    JWKS_REFRESH_DEFAULT >= JWKS_REFRESH_MIN && JWKS_REFRESH_DEFAULT <= JWKS_REFRESH_MAX,
    "JWKS_REFRESH_DEFAULT must lie within [JWKS_REFRESH_MIN, JWKS_REFRESH_MAX]",
);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OauthSettings {
    pub enabled: bool,
    /// AS issuer URL (matches the `iss` claim on access tokens).
    pub issuer: String,
    /// Canonical URL of this resource (matches `aud`). Empty when disabled.
    pub audience: String,
    /// JWKS endpoint. Defaults to `<issuer>/.well-known/jwks.json` at boot
    /// when left empty.
    pub jwks_uri: String,
    /// Background JWKS refresh interval, seconds.
    pub jwks_refresh_seconds: u64,
    /// Public URL exposed via `/.well-known/oauth-protected-resource`.
    /// Defaults to the audience.
    pub resource_url: String,
    /// Public URL of the metadata document, advertised in WWW-Authenticate.
    /// Defaults to `<resource_url>/.well-known/oauth-protected-resource`.
    pub resource_metadata_url: String,
    /// Documentation URL embedded in the metadata document.
    pub documentation_url: String,
}

impl OauthSettings {
    /// Default value for `documentation_url` derived from `resource_url`.
    /// Kept here so that config + wiring agree on the fallback shape.
    pub fn default_documentation_url(&self) -> String {
        format!("{}/docs/auth", self.resource_url.trim_end_matches('/'))
    }
}

impl Default for OauthSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            issuer: String::new(),
            audience: String::new(),
            jwks_uri: String::new(),
            jwks_refresh_seconds: JWKS_REFRESH_DEFAULT,
            resource_url: String::new(),
            resource_metadata_url: String::new(),
            documentation_url: String::new(),
        }
    }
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
            watch: true,
            git: GitConfig::default(),
            oauth: OauthSettings::default(),
        }
    }
}

impl Config {
    pub fn load() -> Result<Self, Box<figment::Error>> {
        let mut cfg: Self = Figment::from(Serialized::defaults(Config::default()))
            .merge(Toml::file("kb-mcp.toml"))
            .merge(Env::prefixed("KBMCP_").split("__"))
            .extract()?;

        // Fill in OAuth defaults derived from other fields so deployments
        // only need to specify the issuer + audience. Bad inputs (e.g. a
        // `resource_url` that does not parse as `scheme://host[…]`) are
        // rejected at this layer rather than silently producing nonsense
        // metadata URLs that confuse MCP clients.
        if cfg.oauth.enabled {
            if cfg.oauth.jwks_uri.is_empty() && !cfg.oauth.issuer.is_empty() {
                cfg.oauth.jwks_uri = format!(
                    "{}/.well-known/jwks.json",
                    cfg.oauth.issuer.trim_end_matches('/')
                );
            }
            if cfg.oauth.resource_url.is_empty() {
                cfg.oauth.resource_url = cfg.oauth.audience.clone();
            }
            if cfg.oauth.resource_metadata_url.is_empty() && !cfg.oauth.resource_url.is_empty() {
                // The resource is typically `https://kb.<domain>/mcp`; the
                // metadata document lives at the host root by RFC 9728.
                let Some(origin) = origin_of(&cfg.oauth.resource_url) else {
                    return Err(Box::new(figment::Error::from(format!(
                        "cannot derive oauth.resource_metadata_url: \
                         oauth.resource_url={:?} is not a valid scheme://host URL. \
                         Fix oauth.resource_url or set oauth.resource_metadata_url explicitly",
                        cfg.oauth.resource_url
                    ))));
                };
                cfg.oauth.resource_metadata_url =
                    format!("{origin}/.well-known/oauth-protected-resource");
            }
            if cfg.oauth.documentation_url.is_empty() {
                cfg.oauth.documentation_url = cfg.oauth.default_documentation_url();
            }
            // Clamp the JWKS refresh interval. An accidentally huge value
            // (e.g. typed `900000` meaning seconds but read as ~10 days)
            // would silently disable rotation pickup. 24h is the longest
            // any sane AS rotation SLA tolerates.
            if cfg.oauth.jwks_refresh_seconds > JWKS_REFRESH_MAX
                || cfg.oauth.jwks_refresh_seconds < JWKS_REFRESH_MIN
            {
                return Err(Box::new(figment::Error::from(format!(
                    "oauth.jwks_refresh_seconds={} out of range [{JWKS_REFRESH_MIN}, {JWKS_REFRESH_MAX}]",
                    cfg.oauth.jwks_refresh_seconds
                ))));
            }
        }
        Ok(cfg)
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

/// Best-effort origin extraction: `https://host[:port]` from a URL string.
/// Rejects userinfo (`user@host`) — a `resource_url` of
/// `https://attacker@kb.example.com/mcp` would otherwise derive a
/// metadata origin of `https://attacker@kb.example.com` and embed the
/// attacker-controlled prefix in every WWW-Authenticate header.
/// Also restricts the scheme to `http`/`https` so a `javascript:` (or
/// other unexpected scheme) cannot be reflected into the header.
fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.trim().split_once("://")?;
    if !matches!(scheme, "http" | "https") {
        return None;
    }
    let host = rest.split('/').next()?;
    if host.is_empty() {
        return None;
    }
    if host.contains('@') {
        return None;
    }
    // Reflecting whitespace (CR/LF, tabs) or control bytes into the
    // WWW-Authenticate header would smuggle response headers / break
    // HTTP framing downstream.
    if host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    Some(format!("{scheme}://{host}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_of_strips_path() {
        assert_eq!(
            origin_of("https://kb.example.com/mcp"),
            Some("https://kb.example.com".to_owned())
        );
        assert_eq!(
            origin_of("https://kb.example.com:8443/mcp/foo"),
            Some("https://kb.example.com:8443".to_owned())
        );
        assert_eq!(origin_of("garbage"), None);
    }

    #[test]
    fn origin_of_rejects_non_http_schemes() {
        // Anything that isn't http/https would otherwise be reflected
        // into the WWW-Authenticate header on every 401.
        assert_eq!(origin_of("javascript://x/mcp"), None);
        assert_eq!(origin_of("file:///etc/passwd"), None);
        assert_eq!(origin_of("ftp://kb.example.com"), None);
    }

    #[test]
    fn origin_of_rejects_whitespace_and_control_in_host() {
        // CR/LF in the host would let an attacker-controlled
        // resource_url smuggle additional response headers when echoed
        // into WWW-Authenticate.
        assert_eq!(origin_of("https://kb.example.com\r\nX-Evil: 1"), None);
        assert_eq!(origin_of("https://kb.example.com\t/mcp"), None);
        assert_eq!(origin_of("https:// kb.example.com/mcp"), None);
    }

    #[test]
    fn origin_of_rejects_userinfo() {
        // userinfo would otherwise be carried into the derived metadata
        // URL and into the WWW-Authenticate header.
        assert_eq!(origin_of("https://user@evil.example.com/mcp"), None);
        assert_eq!(
            origin_of("https://user:pass@evil.example.com:8443/mcp"),
            None
        );
    }
}
