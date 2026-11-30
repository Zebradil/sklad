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
    /// Ignored: the index lives in memory. Still accepted so a deployed
    /// config that sets it keeps loading; startup warns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_db_path: Option<PathBuf>,
    /// IANA TZ identifier for "today" (`kb_next`, `journal_append`, the web
    /// home) and for the dates new files get. Falls back to UTC if the value
    /// cannot be parsed at call time.
    pub journal_tz: String,

    /// The kinds `inbox_capture` and `journal_append` write. The definition
    /// has no property that marks a kind as the inbox or the journal, so
    /// they are named here.
    #[serde(default = "default_inbox_kind")]
    pub inbox_kind: String,
    #[serde(default = "default_journal_kind")]
    pub journal_kind: String,

    /// Run the filesystem watcher that rebuilds the index on out-of-band file
    /// changes. On (`true`) by default. Safe to disable when this process has
    /// exclusive ownership of the KB directory (e.g. a single-replica
    /// container with no external writer): the write path already rebuilds
    /// the index after each commit and startup builds it, so the watcher only
    /// earns its keep when something edits the files behind the server's
    /// back. Disabling it avoids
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

    /// Hostnames accepted in the `/mcp` request `Host` (HTTP/2 `:authority`)
    /// header. The rmcp transport runs a DNS-rebinding guard whose default
    /// allows only loopback (`localhost`/`127.0.0.1`/`::1`), so once the
    /// server sits behind a reverse proxy on a public hostname **every**
    /// request is rejected after auth with "disallowed Host header". Leave
    /// empty (default) to keep the loopback hosts and auto-append the public
    /// host derived from the OAuth audience/resource URL; set explicitly to
    /// override (e.g. a bearer-only public deploy with no OAuth configured).
    /// See `Config::resolved_allowed_hosts`.
    #[serde(default)]
    pub allowed_hosts: Vec<String>,

    /// Read-only HTML surface (owner browse + share links). Off by default.
    #[serde(default)]
    pub web: WebSettings,
}

/// Settings for the read-only HTML surface.
///
/// **Deployment contract.** The owner tier (`GET /` and `GET /<vault path>`)
/// performs **no in-process authentication**: whoever reaches the listener
/// reads every page in the knowledge base. Enabling `web.enabled` is only
/// safe when access control happens at the edge — in the reference deployment
/// the Traefik `chain-authelia-auth` forwardAuth middleware on the WAN
/// entrypoint, with LAN and VPN entrypoints trusted by network position.
/// The server deliberately does not inspect `Remote-User` or any other
/// forwarded identity header, because requiring one would break the LAN and
/// VPN paths that never traverse Authelia.
///
/// The share tier (`GET /s/<id>`) is unauthenticated by design; its
/// authorization is the existence of a non-revoked registry row.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WebSettings {
    /// Serve the HTML surface. Off by default so upgrading an existing
    /// deployment never starts serving the vault unexpectedly.
    pub enabled: bool,
    /// Public origin used to build share URLs (`<base>/s/<id>`). The server
    /// cannot infer its external hostname, so minting requires this to be set.
    pub public_base_url: String,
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
    /// logged at WARN and surfaced via `kb_health.kb_repo_unpushed_commits`;
    /// the pipeline never retries inline.
    pub auto_push: bool,
    pub remote: String,
    pub branch: String,
    /// Periodically `fetch` + integrate `remote/branch` into the working copy
    /// so out-of-band updates (pushed to the repo by other writers) reach this
    /// replica without a restart. Off by default.
    #[serde(default)]
    pub auto_pull: AutoPullSettings,
}

impl Default for GitConfig {
    fn default() -> Self {
        Self {
            auto_push: true,
            remote: "origin".to_owned(),
            branch: "main".to_owned(),
            auto_pull: AutoPullSettings::default(),
        }
    }
}

/// Conflict-resolution strategy for [`AutoPullSettings`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PullStrategy {
    /// `merge --ff-only`: integrate only when the local branch has not
    /// diverged. Safe for read-only replicas; skips (and surfaces via
    /// `kb_repo_behind_remote`) the moment local and remote both committed.
    FfOnly,
    /// `rebase`: replay this replica's unpushed local commits on top of the
    /// fetched remote tip. The right fit when both this server and external
    /// writers commit to the same repo. Conflicts abort cleanly and surface
    /// via `kbmcp_git_pull_conflicts_total`; never leaves conflict markers in
    /// the working tree.
    Rebase,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoPullSettings {
    /// Master switch. Off by default.
    pub enabled: bool,
    /// Seconds between pull attempts. Clamped to
    /// `[AUTO_PULL_INTERVAL_MIN, AUTO_PULL_INTERVAL_MAX]` at load.
    pub interval_secs: u64,
    pub strategy: PullStrategy,
}

impl Default for AutoPullSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_secs: AUTO_PULL_INTERVAL_DEFAULT,
            strategy: PullStrategy::Rebase,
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

/// Floor on `git.auto_pull.interval_secs`. A tighter cadence would spawn
/// near-continuous `git fetch` shell-outs (each bounded by the 30s git
/// timeout) and stall writes behind the rebase gate for little benefit.
pub const AUTO_PULL_INTERVAL_MIN: u64 = 30;
/// Ceiling on `git.auto_pull.interval_secs`. 24h is the longest a replica
/// can sensibly lag the upstream repo before the feature is pointless.
pub const AUTO_PULL_INTERVAL_MAX: u64 = 24 * 60 * 60;
/// Default pull cadence: 5 minutes. Frequent enough that out-of-band
/// updates land promptly, sparse enough that the rebase gate rarely
/// collides with a write.
pub const AUTO_PULL_INTERVAL_DEFAULT: u64 = 300;
const _: () = assert!(
    AUTO_PULL_INTERVAL_DEFAULT >= AUTO_PULL_INTERVAL_MIN
        && AUTO_PULL_INTERVAL_DEFAULT <= AUTO_PULL_INTERVAL_MAX,
    "AUTO_PULL_INTERVAL_DEFAULT must lie within [AUTO_PULL_INTERVAL_MIN, AUTO_PULL_INTERVAL_MAX]",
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

fn default_inbox_kind() -> String {
    kbmcp_tools::write::context::DEFAULT_INBOX_KIND.to_owned()
}

fn default_journal_kind() -> String {
    kbmcp_tools::write::context::DEFAULT_JOURNAL_KIND.to_owned()
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: ([127, 0, 0, 1], 8080).into(),
            metrics_listen: ([127, 0, 0, 1], 9090).into(),
            log_format: LogFormat::Pretty,
            auth_db_path: PathBuf::from("state/auth.sqlite"),
            kb_path: PathBuf::from("../know"),
            index_db_path: None,
            journal_tz: "UTC".to_owned(),
            inbox_kind: default_inbox_kind(),
            journal_kind: default_journal_kind(),
            watch: true,
            git: GitConfig::default(),
            oauth: OauthSettings::default(),
            allowed_hosts: Vec::new(),
            web: WebSettings::default(),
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
                let Some(url) = resource_metadata_url_of(&cfg.oauth.resource_url) else {
                    return Err(Box::new(figment::Error::from(format!(
                        "cannot derive oauth.resource_metadata_url: \
                         oauth.resource_url={:?} is not a valid scheme://host URL. \
                         Fix oauth.resource_url or set oauth.resource_metadata_url explicitly",
                        cfg.oauth.resource_url
                    ))));
                };
                cfg.oauth.resource_metadata_url = url;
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

        // Reject an out-of-range pull cadence rather than silently clamping:
        // a typo'd interval (e.g. seconds vs ms) should fail loudly at boot,
        // matching how `jwks_refresh_seconds` is handled above.
        if cfg.git.auto_pull.enabled {
            let secs = cfg.git.auto_pull.interval_secs;
            if !(AUTO_PULL_INTERVAL_MIN..=AUTO_PULL_INTERVAL_MAX).contains(&secs) {
                return Err(Box::new(figment::Error::from(format!(
                    "git.auto_pull.interval_secs={secs} out of range \
                     [{AUTO_PULL_INTERVAL_MIN}, {AUTO_PULL_INTERVAL_MAX}]"
                ))));
            }
        }
        // A mint with no configured origin would hand the owner a URL like
        // `/s/<id>` with no host — useless, and only discovered when they try
        // to send it. Fail at boot instead.
        if cfg.web.enabled && cfg.web.public_base_url.trim().is_empty() {
            return Err(Box::new(figment::Error::from(
                "web.enabled=true requires web.public_base_url (the public origin \
                 share links are built from, e.g. https://kb.example.com)"
                    .to_owned(),
            )));
        }
        Ok(cfg)
    }

    /// Hosts to pass to the rmcp transport's `Host`-header allowlist.
    ///
    /// rmcp's `StreamableHttpServerConfig` defaults the allowlist to loopback
    /// only; behind a reverse proxy that terminates TLS for a public domain
    /// the inbound `Host` is the public name, so the default rejects every
    /// authenticated request as a "possible DNS rebinding attempt". When the
    /// operator set `allowed_hosts` explicitly we honor it verbatim; otherwise
    /// we keep the loopback defaults (Layer-1 bearer smoke, `kubectl
    /// port-forward`, probes) and append the public host parsed from the OAuth
    /// `resource_url`/`audience`. Entries are bare hosts (no port), which rmcp
    /// matches against any inbound port.
    pub fn resolved_allowed_hosts(&self) -> Vec<String> {
        if !self.allowed_hosts.is_empty() {
            return self.allowed_hosts.clone();
        }
        let mut hosts = vec![
            "localhost".to_string(),
            "127.0.0.1".to_string(),
            "::1".to_string(),
        ];
        if self.oauth.enabled {
            for url in [
                self.oauth.resource_url.as_str(),
                self.oauth.audience.as_str(),
            ] {
                if let Some(host) = host_of(url)
                    && !hosts.contains(&host)
                {
                    hosts.push(host);
                }
            }
        }
        hosts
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

/// RFC 9728 §3.1 metadata URL for a protected resource: the resource's path is
/// inserted *after* the well-known segment, so `https://kb.example.com/mcp`
/// publishes at `https://kb.example.com/.well-known/oauth-protected-resource/mcp`.
/// Only a host-root resource uses the bare well-known path. Returns `None` for
/// anything [`origin_of`] rejects, or a path carrying bytes that must never be
/// reflected into a WWW-Authenticate header.
fn resource_metadata_url_of(url: &str) -> Option<String> {
    const WELL_KNOWN: &str = "/.well-known/oauth-protected-resource";
    let origin = origin_of(url)?;
    let rest = url.trim().split_once("://")?.1;
    // A query or fragment is not part of the resource identifier's path.
    let path = rest
        .split_once('/')
        .map_or("", |(_host, path)| path)
        .split(['?', '#'])
        .next()?
        .trim_end_matches('/');
    if path.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    Some(if path.is_empty() {
        format!("{origin}{WELL_KNOWN}")
    } else {
        format!("{origin}{WELL_KNOWN}/{path}")
    })
}

/// Bare host (no scheme, no path, no port) of a `http(s)://host[:port]/…` URL,
/// reusing [`origin_of`]'s validation. Used to derive the rmcp Host allowlist
/// entry from the OAuth audience. The port is intentionally dropped: rmcp
/// treats a port-less allow entry as matching any inbound port, and Claude.ai
/// reaches the public host over the implicit 443 (no explicit port).
fn host_of(url: &str) -> Option<String> {
    let origin = origin_of(url)?;
    let (_scheme, host) = origin.split_once("://")?;
    // `origin_of` keeps `host[:port]`; strip a trailing `:port` (not an IPv6
    // literal, which `origin_of` would have carried as `[..]`).
    let host = match host.rsplit_once(':') {
        Some((h, _port)) if !host.starts_with('[') => h,
        _ => host,
    };
    Some(host.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_pull_defaults_off_with_rebase() {
        let g = GitConfig::default();
        assert!(!g.auto_pull.enabled);
        assert_eq!(g.auto_pull.strategy, PullStrategy::Rebase);
        assert_eq!(g.auto_pull.interval_secs, AUTO_PULL_INTERVAL_DEFAULT);
    }

    #[test]
    fn pull_strategy_serde_is_kebab_case() {
        assert_eq!(
            serde_json::to_string(&PullStrategy::FfOnly).unwrap(),
            "\"ff-only\""
        );
        assert_eq!(
            serde_json::from_str::<PullStrategy>("\"rebase\"").unwrap(),
            PullStrategy::Rebase
        );
    }

    #[test]
    fn host_of_extracts_bare_host() {
        assert_eq!(
            host_of("https://kb.example.com/mcp"),
            Some("kb.example.com".to_owned())
        );
        // Port stripped — rmcp matches a port-less allow entry against any port.
        assert_eq!(
            host_of("https://kb.example.com:8443/mcp"),
            Some("kb.example.com".to_owned())
        );
        assert_eq!(host_of("not-a-url"), None);
    }

    #[test]
    fn allowed_hosts_derive_from_oauth_audience() {
        let mut cfg = Config::default();
        cfg.oauth.enabled = true;
        cfg.oauth.audience = "https://kb.example.com/mcp".to_owned();
        cfg.oauth.resource_url = "https://kb.example.com/mcp".to_owned();
        let hosts = cfg.resolved_allowed_hosts();
        assert!(hosts.contains(&"localhost".to_owned()));
        assert!(hosts.contains(&"127.0.0.1".to_owned()));
        assert!(hosts.contains(&"::1".to_owned()));
        assert!(hosts.contains(&"kb.example.com".to_owned()));
        // resource_url + audience share a host — appended once, not twice.
        assert_eq!(
            hosts.iter().filter(|h| *h == "kb.example.com").count(),
            1
        );
    }

    #[test]
    fn allowed_hosts_explicit_override_wins() {
        let mut cfg = Config::default();
        cfg.oauth.enabled = true;
        cfg.oauth.audience = "https://kb.example.com/mcp".to_owned();
        cfg.allowed_hosts = vec!["only.example.com".to_owned()];
        // Explicit list is honored verbatim — no loopback, no derived host.
        assert_eq!(cfg.resolved_allowed_hosts(), vec!["only.example.com"]);
    }

    #[test]
    fn allowed_hosts_default_is_loopback_only_without_oauth() {
        let cfg = Config::default();
        assert_eq!(
            cfg.resolved_allowed_hosts(),
            vec!["localhost", "127.0.0.1", "::1"]
        );
    }

    #[test]
    fn resource_metadata_url_inserts_resource_path() {
        // RFC 9728 §3.1: the path goes after the well-known segment, not before.
        assert_eq!(
            resource_metadata_url_of("https://kb.example.com/mcp").as_deref(),
            Some("https://kb.example.com/.well-known/oauth-protected-resource/mcp")
        );
        // Host-root resource keeps the bare well-known path.
        assert_eq!(
            resource_metadata_url_of("https://kb.example.com").as_deref(),
            Some("https://kb.example.com/.well-known/oauth-protected-resource")
        );
        assert_eq!(
            resource_metadata_url_of("https://kb.example.com/mcp/").as_deref(),
            Some("https://kb.example.com/.well-known/oauth-protected-resource/mcp")
        );
        assert_eq!(
            resource_metadata_url_of("https://user@evil.example.com/mcp"),
            None
        );
        assert_eq!(
            resource_metadata_url_of("https://kb.example.com/mcp\r\nX-Evil: 1"),
            None
        );
    }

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

    #[test]
    fn a_config_with_the_retired_index_db_path_still_loads() {
        let cfg: Config = Figment::from(Serialized::defaults(Config::default()))
            .merge(Toml::string("index_db_path = \"/data/state/index.sqlite\""))
            .extract()
            .unwrap();
        assert!(cfg.index_db_path.is_some());
    }
}
