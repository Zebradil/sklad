use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use notify_debouncer_mini::new_debouncer;
use tokio::sync::mpsc;

use crate::kb::Kb;

/// Atomic counters the server crate hands to the watcher so it can publish
/// liveness signals (last event timestamp + last roundtrip lag) without the
/// storage crate depending on the server crate's `ServerStatus` type.
#[derive(Default, Clone)]
pub struct WatcherSignal {
    pub last_event_ms: Arc<AtomicU64>,
    pub last_lag_ms: Arc<AtomicU64>,
}

fn should_ignore(path: &Path) -> bool {
    for component in path.components() {
        if let std::path::Component::Normal(s) = component {
            let name = s.to_string_lossy();
            // `.kb/` holds the definition and templates: a change there
            // reloads them.
            if name == "node_modules" || (name.starts_with('.') && name != ".kb") {
                return true;
            }
        }
    }
    false
}

/// Watches the vault and rebuilds the whole snapshot after each burst of
/// changes (plan 13 §10).
pub fn start_watcher(kb: Arc<Kb>, signal: Option<WatcherSignal>) -> anyhow::Result<()> {
    let root_path = kb.root().to_path_buf();
    let root_path_for_filter = root_path.clone();
    let (tx, mut rx) = mpsc::channel::<Instant>(256);
    let (init_tx, init_rx) = std::sync::mpsc::channel::<anyhow::Result<()>>();

    let handle = tokio::runtime::Handle::try_current()
        .map_err(|_| anyhow::anyhow!("start_watcher must be called from within a Tokio runtime"))?;

    std::thread::spawn(move || {
        let callback = move |res: notify_debouncer_mini::DebounceEventResult| match res {
            Ok(notify_debouncer_mini::DebouncedEventBatch::Events(events)) => {
                let relevant = events.iter().any(|event| {
                    let rel = event
                        .path
                        .strip_prefix(&root_path_for_filter)
                        .unwrap_or(&event.path);
                    !should_ignore(rel)
                });
                if relevant && let Err(e) = handle.block_on(tx.send(Instant::now())) {
                    tracing::error!(error = %e, "watcher channel closed");
                }
            }
            Ok(notify_debouncer_mini::DebouncedEventBatch::Rescan) => {
                tracing::warn!("watcher missed events; rebuilding");
                handle.block_on(tx.send(Instant::now())).ok();
            }
            Ok(_) => {}
            Err(e) => {
                tracing::error!(error = %e, "watcher error");
            }
        };

        let mut debouncer = match new_debouncer(Duration::from_millis(250), callback) {
            Ok(d) => d,
            Err(e) => {
                init_tx
                    .send(Err(anyhow::anyhow!("failed to create debouncer: {e}")))
                    .ok();
                return;
            }
        };

        if let Err(e) = debouncer
            .watcher()
            .watch(&root_path, notify::RecursiveMode::Recursive)
        {
            init_tx
                .send(Err(anyhow::anyhow!(
                    "failed to watch {}: {e}",
                    root_path.display()
                )))
                .ok();
            return;
        }

        init_tx.send(Ok(())).ok();

        loop {
            std::thread::park();
        }
    });

    init_rx
        .recv()
        .map_err(|_| anyhow::anyhow!("watcher thread exited before initialization"))??;

    tokio::spawn(async move {
        while let Some(mut received_at) = rx.recv().await {
            // One rebuild covers every event queued behind it.
            let mut events = 1u64;
            while let Ok(at) = rx.try_recv() {
                received_at = received_at.min(at);
                events += 1;
            }
            metrics::counter!("kbmcp_watcher_events_total", "kind" => "changed").increment(events);
            kb.rebuild_async().await;
            if let Some(sig) = signal.as_ref() {
                let lag_ms = received_at.elapsed().as_millis() as u64;
                sig.last_lag_ms.store(lag_ms, Ordering::Relaxed);
                let now_ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                sig.last_event_ms.store(now_ms, Ordering::Relaxed);
            }
        }
    });

    Ok(())
}
