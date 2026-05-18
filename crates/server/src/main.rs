use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;
use kbmcp_auth::TokenStore;
use kbmcp_server::config::{Config, LogFormat};
use kbmcp_storage::fs::Root;
use kbmcp_storage::index::Index;
use kbmcp_tools::KbMcpHandler;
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
        log_format = ?config.log_format,
        auth_db = %config.auth_db_path.display(),
        kb_path = %config.kb_path.display(),
        index_db = %config.index_db_path.display(),
        version = %server_version,
        "starting kb-mcp server",
    );

    let token_store = TokenStore::open(&config.auth_db_path)
        .await
        .map_err(anyhow::Error::from)?;
    token_store.migrate().await.map_err(anyhow::Error::from)?;
    tracing::info!("auth database initialized");

    let root = Arc::new(Root::new(config.kb_path.clone())?);
    let index = Arc::new(Index::open(&config.index_db_path).await?);
    tracing::info!("index database initialized");

    kbmcp_storage::watcher::start_watcher(Arc::clone(&root), Arc::clone(&index))?;
    tracing::info!("file watcher started");

    kbmcp_storage::reindex::full_reindex(&root, &index).await?;

    let ct = tokio_util::sync::CancellationToken::new();

    let journal_tz = config.journal_tz.clone();
    let mcp_service = StreamableHttpService::new(
        move || {
            Ok(KbMcpHandler::new(
                server_version.clone(),
                Arc::clone(&root),
                Arc::clone(&index),
                journal_tz.clone(),
            ))
        },
        LocalSessionManager::default().into(),
        StreamableHttpServerConfig::default().with_cancellation_token(ct.child_token()),
    );

    let auth = kbmcp_server::auth_layer::AuthLayer::new(token_store);

    let router = Router::new()
        .route("/healthz", get(|| async { StatusCode::OK }))
        .nest_service("/mcp", auth.layer(mcp_service));

    let listener = tokio::net::TcpListener::bind(config.listen).await?;
    tracing::info!(addr = %listener.local_addr()?, "listening");

    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal(ct))
        .await?;

    tracing::info!("server shut down");
    Ok(())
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
