use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;
use kbmcp_auth::TokenStore;
use kbmcp_domain::policy::PolicyConfig;
use kbmcp_domain::templates::Templates;
use kbmcp_server::config::{Config, LogFormat};
use kbmcp_storage::fs::Root;
use kbmcp_storage::git::Repo;
use kbmcp_storage::index::Index;
use kbmcp_storage::write::WritePipeline;
use kbmcp_tools::KbMcpHandler;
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

    // Write pipeline + templates cache for mutating tools (sub-plan 07).
    let repo = Repo::open_or_init(root.path())?;
    let pipeline = WritePipeline::new(
        (*root).clone(),
        Arc::new(Mutex::new(repo)),
        (*index).clone(),
        PolicyConfig::default(),
        "kb-mcp".to_owned(),
        "noreply@kb-mcp.local".to_owned(),
    );
    let templates = Arc::new(Templates::load(root.path()));
    let write_ctx = WriteCtx::new(
        pipeline,
        Arc::clone(&index),
        Arc::clone(&root),
        Arc::clone(&templates),
        config.journal_tz.clone(),
    );

    let read_tool_count = kbmcp_tools::READ_TOOLS.len() as u32;
    let write_tool_count = kbmcp_tools::WRITE_TOOLS.len() as u32;
    let stub_tool_count = kbmcp_tools::stubs::STUB_TOOLS.len() as u32;
    tracing::info!(
        read_tools = read_tool_count,
        write_tools = write_tool_count,
        stub_tools = stub_tool_count,
        "tool registry: {read_tool_count} read + {write_tool_count} write + {stub_tool_count} stubs",
    );

    let ct = tokio_util::sync::CancellationToken::new();

    let mcp_service = StreamableHttpService::new(
        move || {
            Ok(KbMcpHandler::new_with_write(
                server_version.clone(),
                Arc::clone(&root),
                Arc::clone(&index),
                write_ctx.clone(),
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
