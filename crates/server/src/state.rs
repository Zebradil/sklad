//! Shared runtime state for axum handlers. Currently only `/readyz` reads
//! from this: it needs the KB git path to open the repo for the readiness
//! check. Process-wide health (uptime, last write, watcher lag) lives in
//! `kbmcp_tools::kb::health::HealthState`, which is the source of truth for
//! the `kb_health` tool.

use std::path::PathBuf;
use std::sync::Arc;

pub struct ServerStatus {
    pub kb_path: PathBuf,
}

impl ServerStatus {
    pub fn new(kb_path: PathBuf) -> Arc<Self> {
        Arc::new(Self { kb_path })
    }
}
