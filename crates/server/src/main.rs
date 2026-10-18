use std::sync::{Arc, Mutex};
use std::time::Duration;

use kbmcp_auth::{JwksCache, OauthConfig, Scope, ShareStore, TokenStore};
use kbmcp_domain::policy::PolicyConfig;
use kbmcp_domain::templates::Templates;
use kbmcp_server::config::{Config, LogFormat};
use kbmcp_server::health::ReadyState;
use kbmcp_server::router::{OauthMetadataRoutes, RouterParts};
use kbmcp_server::web::WebState;
use kbmcp_server::well_known::{MetadataBody, ProtectedResourceMetadata};
use kbmcp_storage::fs::Root;
use kbmcp_storage::git::Repo;
use kbmcp_storage::index::Index;
use kbmcp_storage::watcher::WatcherSignal;
use kbmcp_storage::write::{
    AutoPullConfig, AutoPushConfig, PreflightOutcome, PullOutcome, PullStrategy, WritePipeline,
};
use kbmcp_tools::KbMcpHandler;
use kbmcp_tools::kb::health::HealthState;
use kbmcp_tools::write::WriteCtx;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use tower::Layer;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let config = Config::load()?;
    init_tracing(config.log_format);

    config.warn_on_public_bind();

    let server_version = kbmcp_tools::version().to_owned();

    tracing::info!(
        listen = %config.listen,
        metrics_listen = %config.metrics_listen,
        log_format = ?config.log_format,
        auth_db = %config.auth_db_path.display(),
        kb_path = %config.kb_path.display(),
        index_db = %config.index_db_path.display(),
        version = %server_version,
        "starting kb-mcp server",
    );

    kbmcp_server::metrics::install(config.metrics_listen)?;
    tracing::info!(addr = %config.metrics_listen, "metrics endpoint listening");

    let token_store = TokenStore::open(&config.auth_db_path)
        .await
        .map_err(anyhow::Error::from)?;
    token_store.migrate().await.map_err(anyhow::Error::from)?;
    let share_store = ShareStore::open(&config.auth_db_path)
        .await
        .map_err(anyhow::Error::from)?;
    share_store.migrate().await.map_err(anyhow::Error::from)?;
    tracing::info!("auth database initialized");

    let root = Arc::new(Root::new(config.kb_path.clone())?);
    let index = Arc::new(Index::open(&config.index_db_path).await?);
    tracing::info!("index database initialized");

    let watcher_signal = WatcherSignal::default();
    let last_lag_ms = Arc::clone(&watcher_signal.last_lag_ms);

    if config.watch {
        kbmcp_storage::watcher::start_watcher(
            Arc::clone(&root),
            Arc::clone(&index),
            Some(watcher_signal),
        )?;
        tracing::info!("file watcher started");
    } else {
        tracing::info!(
            "file watcher disabled (watch = false); index stays current via the \
             write path and startup reindex, but out-of-band edits are not picked \
             up until the next write to that file or a restart"
        );
    }

    kbmcp_storage::reindex::full_reindex(&root, &index).await?;

    // Refuse to start against an uninitialized KB rather than silently
    // `git init`-ing it. The operator runs `kb-mcp init` to bootstrap.
    let unmet = kbmcp_storage::bootstrap::check(root.path());
    if !unmet.is_empty() {
        let details = unmet
            .iter()
            .map(|u| format!("  - {u}"))
            .collect::<Vec<_>>()
            .join("\n");
        anyhow::bail!(
            "knowledge base at {} is not initialized:\n{details}\n\nRun `kb-mcp init` (path: {}) first.",
            config.kb_path.display(),
            config.kb_path.display(),
        );
    }

    let repo = Repo::open(root.path())?;
    let mut pipeline = WritePipeline::new(
        (*root).clone(),
        Arc::new(Mutex::new(repo)),
        (*index).clone(),
        PolicyConfig::default(),
        "kb-mcp".to_owned(),
        "noreply@kb-mcp.local".to_owned(),
    );
    if config.git.auto_push {
        let cfg = AutoPushConfig {
            remote: config.git.remote.clone(),
            branch: config.git.branch.clone(),
            git_ssh_command: std::env::var("GIT_SSH_COMMAND").ok(),
        };
        pipeline = pipeline.with_auto_push(cfg);
        // Pre-flight verifies the remote is reachable; warn-only so the
        // operator notices SSH key / host-trust issues at startup. Detached:
        // `git ls-remote` has a 30s wall clock, and `await`-ing it here would
        // delay the HTTP listener bind by the same window. The JoinHandle is
        // discarded — the task continues to run and logs its own result.
        let preflight_pipeline = pipeline.clone();
        let remote = config.git.remote.clone();
        let branch = config.git.branch.clone();
        tokio::task::spawn_blocking(move || {
            let outcome: PreflightOutcome = preflight_pipeline.preflight_remote();
            tracing::info!(
                remote = %remote,
                branch = %branch,
                preflight = %outcome.as_label(),
                "git auto_push pre-flight complete",
            );
            // Per-reason label so an operator can tell SSH key/host-trust
            // misconfig (non_zero_exit) from a transient outage (timeout)
            // or missing git binary (spawn_failed).
            metrics::counter!(
                "kbmcp_git_preflight_total",
                "result" => outcome.as_label(),
            )
            .increment(1);
        });
    }
    if config.git.auto_pull.enabled {
        let strategy = match config.git.auto_pull.strategy {
            kbmcp_server::config::PullStrategy::FfOnly => PullStrategy::FfOnly,
            kbmcp_server::config::PullStrategy::Rebase => PullStrategy::Rebase,
        };
        let cfg = AutoPullConfig {
            remote: config.git.remote.clone(),
            branch: config.git.branch.clone(),
            strategy,
            git_ssh_command: std::env::var("GIT_SSH_COMMAND").ok(),
        };
        pipeline = pipeline.with_auto_pull(cfg);

        // Periodic pull loop. Detached: it owns its own clone of the pipeline
        // and runs for the process lifetime. First tick fires one interval in
        // (not at boot) so it doesn't race the startup full-reindex above.
        let pull_pipeline = pipeline.clone();
        let interval_secs = config.git.auto_pull.interval_secs;
        let remote = config.git.remote.clone();
        let branch = config.git.branch.clone();
        let strategy_label = match config.git.auto_pull.strategy {
            kbmcp_server::config::PullStrategy::FfOnly => "ff-only",
            kbmcp_server::config::PullStrategy::Rebase => "rebase",
        };
        tracing::info!(
            remote = %remote, branch = %branch, strategy = strategy_label,
            interval_secs, "git auto_pull enabled",
        );
        tokio::spawn(async move {
            let period = std::time::Duration::from_secs(interval_secs);
            let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
            loop {
                ticker.tick().await;
                let outcome = pull_pipeline.pull_once().await;
                metrics::counter!(
                    "kbmcp_git_pull_total",
                    "result" => outcome.as_label(),
                )
                .increment(1);
                match outcome {
                    PullOutcome::UpToDate | PullOutcome::Updated => {
                        metrics::gauge!("kb_repo_behind_remote").set(0.0);
                    }
                    PullOutcome::Diverged => {
                        metrics::gauge!("kb_repo_behind_remote").set(1.0);
                        metrics::counter!("kbmcp_git_pull_conflicts_total").increment(1);
                    }
                    PullOutcome::StuckState => {
                        metrics::gauge!("kb_repo_behind_remote").set(1.0);
                        metrics::counter!("kbmcp_git_pull_conflicts_total").increment(1);
                        tracing::error!(
                            remote = %remote, branch = %branch,
                            "git auto_pull halted: repo left mid-rebase, manual fix required",
                        );
                        break;
                    }
                    PullOutcome::FetchFailed
                    | PullOutcome::Timeout
                    | PullOutcome::SpawnFailed
                    | PullOutcome::NotConfigured => {
                        // Transient/network (or unreachable NotConfigured):
                        // leave the gauge as-is and retry next tick.
                    }
                }
            }
        });
    }
    let templates = Arc::new(Templates::load(root.path()));
    let write_ctx = WriteCtx::new(
        pipeline,
        Arc::clone(&index),
        Arc::clone(&root),
        Arc::clone(&templates),
        config.journal_tz.clone(),
    );

    let server_status = kbmcp_server::state::ServerStatus::new(config.kb_path.clone());
    let health_state = HealthState::new(
        server_version.clone(),
        config.kb_path.clone(),
        Arc::clone(&last_lag_ms),
    );

    let read_tool_count = kbmcp_tools::READ_TOOLS.len() as u32;
    let write_tool_count = kbmcp_tools::WRITE_TOOLS.len() as u32;
    let stub_tool_count = kbmcp_tools::stubs::STUB_TOOLS.len() as u32;
    let admin_tool_count = kbmcp_tools::ADMIN_TOOLS.len() as u32;
    tracing::info!(
        read_tools = read_tool_count,
        write_tools = write_tool_count,
        stub_tools = stub_tool_count,
        admin_tools = admin_tool_count,
        "tool registry: {read_tool_count} read + {write_tool_count} write + {stub_tool_count} stubs + {admin_tool_count} admin",
    );

    spawn_samplers(Arc::clone(&index), config.kb_path.clone());

    let ct = tokio_util::sync::CancellationToken::new();

    let handler_root = Arc::clone(&root);
    let handler_index = Arc::clone(&index);
    let handler_health = Arc::clone(&health_state);
    let handler_version = server_version.clone();
    let handler_ctx = write_ctx;
    // The share tools are always advertised (the tool router is static), but
    // only wired to a registry when the HTML surface is on — off, they answer
    // "not configured", the same way the write tools do without a write
    // context. A link nothing can serve is worse than no link.
    let handler_shares = config.web.enabled.then(|| kbmcp_tools::share::ShareCtx {
        store: share_store.clone(),
        public_base_url: config.web.public_base_url.clone(),
    });
    let mcp_service = StreamableHttpService::new(
        move || {
            let handler = KbMcpHandler::new_with_write(
                handler_version.clone(),
                Arc::clone(&handler_root),
                Arc::clone(&handler_index),
                handler_ctx.clone(),
                Some(Arc::clone(&handler_health)),
            );
            Ok(match &handler_shares {
                Some(shares) => handler.with_shares(shares.clone()),
                None => handler,
            })
        },
        LocalSessionManager::default().into(),
        // rmcp's default Host allowlist is loopback-only; behind a reverse
        // proxy on a public domain that rejects every request post-auth as a
        // DNS-rebinding attempt. Feed it the resolved allowlist (loopback +
        // the OAuth public host, or an explicit `allowed_hosts` override).
        StreamableHttpServerConfig::default()
            .with_allowed_hosts(config.resolved_allowed_hosts())
            .with_cancellation_token(ct.child_token()),
    );

    // OAuth Resource-Server wiring. When enabled the AuthLayer dispatches
    // JWTs to the JWKS cache; bearer kbsk_… tokens keep flowing through the
    // existing store. The protected-resource metadata document is served at
    // the RFC 9728 well-known path and advertised in the WWW-Authenticate
    // header on 401s from the OAuth path.
    let mut auth = kbmcp_server::auth_layer::AuthLayer::new(token_store);
    let oauth_metadata_doc = if config.oauth.enabled {
        // Fail closed: an enabled-but-empty OAuth section would silently
        // 401 every request with no diagnostic. Collect all missing
        // fields in one pass so the operator gets the full list, not one
        // restart per missing field.
        let missing: Vec<&str> = [
            ("issuer", &config.oauth.issuer),
            ("audience", &config.oauth.audience),
            ("resource_url", &config.oauth.resource_url),
            ("jwks_uri", &config.oauth.jwks_uri),
            ("resource_metadata_url", &config.oauth.resource_metadata_url),
        ]
        .into_iter()
        .filter_map(|(name, v)| v.is_empty().then_some(name))
        .collect();
        if !missing.is_empty() {
            anyhow::bail!(
                "oauth.enabled=true but the following oauth.* fields are empty (or could not be derived): {}",
                missing.join(", "),
            );
        }
        let oauth_cfg = OauthConfig {
            issuer: config.oauth.issuer.clone(),
            audience: config.oauth.audience.clone(),
            jwks_uri: config.oauth.jwks_uri.clone(),
            jwks_refresh: Duration::from_secs(config.oauth.jwks_refresh_seconds),
        };
        let cache = JwksCache::new(oauth_cfg).map_err(|e| anyhow::anyhow!("{e}"))?;
        auth = auth.with_oauth(cache, config.oauth.resource_metadata_url.clone());
        let doc = ProtectedResourceMetadata {
            resource: config.oauth.resource_url.clone(),
            authorization_servers: vec![config.oauth.issuer.clone()],
            bearer_methods_supported: vec!["header".to_owned()],
            scopes_supported: Scope::ALL.iter().map(|s| s.as_str().to_owned()).collect(),
            resource_documentation: config.oauth.documentation_url.clone(),
        };
        tracing::info!(
            issuer = %config.oauth.issuer,
            audience = %config.oauth.audience,
            "OAuth 2.1 Resource Server enabled",
        );
        // Precompute the JSON body so every discovery hit serves cached
        // bytes — no clone + serde re-serialize per request.
        Some(MetadataBody::new(&doc))
    } else {
        None
    };

    let ready_state = ReadyState {
        index: Arc::clone(&index),
        status: Arc::clone(&server_status),
    };

    let oauth_metadata = oauth_metadata_doc.map(|body| {
        const WELL_KNOWN_ROOT: &str = "/.well-known/oauth-protected-resource";
        // RFC 9728 §3.1 puts the resource's path after the well-known segment
        // (`…/oauth-protected-resource/mcp`), which is where MCP clients look
        // first. Serve the host-root form as well: it is what the deployed
        // edge routes and what already-configured clients cached.
        let meta_path = config
            .oauth
            .resource_metadata_url
            .rsplit_once(WELL_KNOWN_ROOT)
            .map_or_else(
                || WELL_KNOWN_ROOT.to_owned(),
                |(_origin, suffix)| format!("{WELL_KNOWN_ROOT}{suffix}"),
            );
        let mut paths = vec![WELL_KNOWN_ROOT.to_owned()];
        if meta_path != WELL_KNOWN_ROOT {
            paths.push(meta_path);
        }
        OauthMetadataRoutes { paths, body }
    });

    let web = config.web.enabled.then(|| {
        tracing::warn!(
            public_base_url = %config.web.public_base_url,
            "read-only HTML surface enabled: the owner tier has NO in-process \
             authentication — every page is served to whoever reaches this \
             listener. Ensure edge authentication (forwardAuth) or a trusted \
             network fronts it.",
        );
        WebState {
            index: Arc::clone(&index),
            root: Arc::clone(&root),
            shares: share_store.clone(),
            public_base_url: config.web.public_base_url.clone(),
            timezone: config.journal_tz.clone(),
        }
    });

    let router = kbmcp_server::router::build(
        auth.layer(mcp_service),
        RouterParts {
            ready: Some(ready_state),
            oauth_metadata,
            web,
        },
    );

    let listener = tokio::net::TcpListener::bind(config.listen).await?;
    tracing::info!(addr = %listener.local_addr()?, "listening");

    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal(ct))
        .await?;

    tracing::info!("server shut down");
    Ok(())
}

fn spawn_samplers(index: Arc<Index>, kb_path: std::path::PathBuf) {
    let idx = Arc::clone(&index);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(30));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            if let Ok(n) = idx.entity_count().await {
                metrics::gauge!("kbmcp_index_entities").set(n as f64);
            }
            if let Ok(n) = idx.task_count().await {
                metrics::gauge!("kbmcp_index_tasks").set(n as f64);
            }
        }
    });

    let kp = kb_path;
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(3600));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let kp_inner = kp.clone();
            if let Ok(size) =
                tokio::task::spawn_blocking(move || dir_size(&kp_inner.join(".git"))).await
            {
                metrics::gauge!("kbmcp_git_repo_size_bytes").set(size as f64);
            }
        }
    });
}

fn dir_size(path: &std::path::Path) -> u64 {
    let mut total: u64 = 0;
    let Ok(rd) = std::fs::read_dir(path) else {
        return 0;
    };
    for entry in rd.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            total = total.saturating_add(dir_size(&entry.path()));
        } else {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

async fn shutdown_signal(ct: tokio_util::sync::CancellationToken) {
    let ctrl_c = tokio::signal::ctrl_c();

    #[cfg(unix)]
    {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sigterm) => {
                tokio::select! {
                    _ = ctrl_c => tracing::info!("received SIGINT"),
                    _ = sigterm.recv() => tracing::info!("received SIGTERM"),
                }
            }
            Err(err) => {
                tracing::warn!(%err, "failed to register SIGTERM handler, falling back to SIGINT only");
                ctrl_c.await.ok();
                tracing::info!("received SIGINT");
            }
        }
    }

    #[cfg(not(unix))]
    {
        ctrl_c.await.ok();
        tracing::info!("received SIGINT");
    }

    ct.cancel();
}

fn init_tracing(format: LogFormat) {
    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());

    match format {
        LogFormat::Json => {
            tracing_subscriber::registry()
                .with(env_filter)
                .with(tracing_subscriber::fmt::layer().json())
                .init();
        }
        LogFormat::Pretty => {
            tracing_subscriber::registry()
                .with(env_filter)
                .with(tracing_subscriber::fmt::layer())
                .init();
        }
    }
}
