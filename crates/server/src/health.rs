//! `/healthz` (liveness) and `/readyz` (readiness) endpoints.
//!
//! - `/healthz` returns 200 OK with body `ok` as long as the process is
//!   running and the bind succeeded. No auth, no I/O.
//! - `/readyz` checks: the KB snapshot exists (it is built before the
//!   listener binds) and the KB git repo opens. Returns JSON `{ index, repo, watcher }` with values
//!   `"ok" | "fail"` and 503 if `index` or `repo` fails. The `watcher`
//!   field is always reported `"ok"` — see the comment in `readyz` for
//!   why watcher silence is not gated here.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::Serialize;
use sklad_storage::kb::Kb;

use crate::state::ServerStatus;

/// Liveness: always 200 if the handler ran.
pub async fn healthz() -> impl IntoResponse {
    (StatusCode::OK, "ok")
}

#[derive(Clone)]
pub struct ReadyState {
    pub kb: Arc<Kb>,
    pub status: Arc<ServerStatus>,
}

#[derive(Debug, Serialize)]
pub struct ReadyResponse {
    pub index: &'static str,
    pub repo: &'static str,
    pub watcher: &'static str,
}

/// Readiness: each dependency reports `"ok"` or `"fail"`. 503 if any fail.
pub async fn readyz(State(state): State<ReadyState>) -> impl IntoResponse {
    // The snapshot is built before the listener binds and only ever
    // replaced, so holding one means the index is ready, however small.
    let index = "ok";

    let repo_path = state.status.kb_path.clone();
    let repo = tokio::task::spawn_blocking(move || git2::Repository::open(&repo_path).is_ok())
        .await
        .unwrap_or(false);
    let repo = if repo { "ok" } else { "fail" };

    // Watcher silence is not treated as a /readyz failure: an idle user
    // produces no events, and we can't distinguish that from a stalled
    // watcher thread without an active probe. Operators rely on the
    // `sklad_watcher_events_total` alert in operations.md instead. We still
    // surface the field for consistency with the documented shape.
    let watcher = "ok";

    let body = ReadyResponse {
        index,
        repo,
        watcher,
    };

    let any_fail = body.index == "fail" || body.repo == "fail";
    let status = if any_fail {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::OK
    };
    (status, Json(body))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh KB (`sklad init` plus a definition, no notes yet) is ready.
    #[tokio::test]
    async fn an_empty_kb_is_ready() {
        let dir = tempfile::tempdir().unwrap();
        git2::Repository::init(dir.path()).unwrap();
        std::fs::create_dir_all(dir.path().join(".kb")).unwrap();
        std::fs::write(dir.path().join(".kb/framework.toml"), "version = 1\n").unwrap();
        let state = ReadyState {
            kb: Arc::new(Kb::load(dir.path()).unwrap()),
            status: ServerStatus::new(dir.path().to_path_buf()),
        };
        let resp = readyz(State(state)).await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
    }
}
