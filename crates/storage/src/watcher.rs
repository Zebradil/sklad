use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use notify_debouncer_mini::new_debouncer;
use tokio::sync::mpsc;

use crate::fs::Root;
use crate::index::Index;
use crate::parse_file;
use crate::reindex::reindex_subtree;

/// Atomic counters the server crate hands to the watcher so it can publish
/// liveness signals (last event timestamp + last roundtrip lag) without the
/// storage crate depending on the server crate's `ServerStatus` type.
#[derive(Default, Clone)]
pub struct WatcherSignal {
    pub last_event_ms: Arc<AtomicU64>,
    pub last_lag_ms: Arc<AtomicU64>,
}

#[derive(Debug)]
pub enum WatchEvent {
    Changed(PathBuf),
    Removed(PathBuf),
    DirectoryRemoved(PathBuf),
    DirectoryChanged(PathBuf),
}

fn should_ignore(path: &Path) -> bool {
    for component in path.components() {
        if let std::path::Component::Normal(s) = component {
            let name = s.to_string_lossy();
            if matches!(
                name.as_ref(),
                ".git" | ".obsidian" | ".trash" | "node_modules"
            ) || name.starts_with('.')
            {
                return true;
            }
        }
    }
    false
}

pub fn start_watcher(
    root: Arc<Root>,
    index: Arc<Index>,
    signal: Option<WatcherSignal>,
) -> anyhow::Result<()> {
    let root_path = root.path().to_path_buf();
    let root_path_for_filter = root_path.clone();
    let (tx, mut rx) = mpsc::channel::<(WatchEvent, Instant)>(256);
    let (init_tx, init_rx) = std::sync::mpsc::channel::<anyhow::Result<()>>();

    let handle = tokio::runtime::Handle::try_current()
        .map_err(|_| anyhow::anyhow!("start_watcher must be called from within a Tokio runtime"))?;

    std::thread::spawn(move || {
        let callback = move |res: notify_debouncer_mini::DebounceEventResult| match res {
            Ok(notify_debouncer_mini::DebouncedEventBatch::Events(events)) => {
                for event in events {
                    let path = &event.path;
                    let rel = path.strip_prefix(&root_path_for_filter).unwrap_or(path);
                    if should_ignore(rel) {
                        continue;
                    }
                    let is_md = path.extension().is_some_and(|ext| ext == "md");
                    let ev = match path.try_exists() {
                        Ok(true) => {
                            if path.is_dir() {
                                WatchEvent::DirectoryChanged(path.clone())
                            } else if is_md {
                                WatchEvent::Changed(path.clone())
                            } else {
                                continue; // non-md, non-dir existing file
                            }
                        }
                        Ok(false) => {
                            if is_md {
                                WatchEvent::Removed(path.clone())
                            } else {
                                // Treat any non-existing non-md path as a possible directory
                                // removal — handles names with dots (e.g. projects/foo.v1/).
                                WatchEvent::DirectoryRemoved(path.clone())
                            }
                        }
                        Err(e) => {
                            tracing::warn!(path = %path.display(), error = %e, "filesystem error checking path; skipping");
                            continue;
                        }
                    };
                    if let Err(e) = handle.block_on(tx.send((ev, Instant::now()))) {
                        tracing::error!(error = %e, "watcher channel closed");
                        return;
                    }
                }
            }
            Ok(notify_debouncer_mini::DebouncedEventBatch::Rescan) => {
                // shortcut: no full rescan on missed events, add one if drift shows up.
                tracing::warn!("watcher missed events; index may be stale until next change");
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
        while let Some((event, received_at)) = rx.recv().await {
            let kind_label = match &event {
                WatchEvent::Changed(_) => "changed",
                WatchEvent::Removed(_) => "removed",
                WatchEvent::DirectoryRemoved(_) => "directory_removed",
                WatchEvent::DirectoryChanged(_) => "directory_changed",
            };
            metrics::counter!("kbmcp_watcher_events_total", "kind" => kind_label).increment(1);
            match event {
                WatchEvent::Changed(abs_path) => {
                    if let Some(rel_path) = root.relative(&abs_path) {
                        // Skip the parse + upsert when the file's on-disk mtime
                        // already matches the indexed row. Spurious filesystem
                        // events (attribute-only notifications on some volumes)
                        // leave mtime untouched, so this drops them for free
                        // instead of re-parsing and re-writing the index.
                        let path_key = rel_path.to_string_lossy().replace('\\', "/");
                        if let Some(disk_mtime) = crate::fs_mtime_secs(&abs_path)
                            && matches!(index.entity_mtime(&path_key).await, Ok(Some(stored)) if stored == disk_mtime)
                        {
                            metrics::counter!("kbmcp_watcher_skipped_total", "kind" => "changed")
                                .increment(1);
                            continue;
                        }
                        match parse_file(&root, &abs_path, &rel_path) {
                            Ok((entity, tasks)) => {
                                if let Err(e) = index.upsert_entity(&entity, &tasks).await {
                                    tracing::error!(path = %rel_path.display(), error = %e, "failed to upsert after watch event");
                                } else {
                                    tracing::debug!(path = %rel_path.display(), tasks = tasks.len(), "reindexed");
                                }
                            }
                            Err(e) if crate::is_unrecognized_path(&e) => {
                                tracing::trace!(path = %rel_path.display(), "skipping non-KB file after watch event");
                            }
                            Err(e) => {
                                tracing::warn!(path = %rel_path.display(), error = %e, "failed to parse after watch event");
                            }
                        }
                    }
                }
                WatchEvent::Removed(abs_path) => {
                    if let Some(rel_path) = root.relative(&abs_path) {
                        let path_str = rel_path.to_string_lossy().replace('\\', "/");
                        if let Err(e) = index.delete_entity(&path_str).await {
                            tracing::error!(path = %path_str, error = %e, "failed to delete after watch event");
                        } else {
                            tracing::debug!(path = %path_str, "removed from index");
                        }
                    }
                }
                WatchEvent::DirectoryRemoved(abs_path) => {
                    if let Some(rel_path) = root.relative(&abs_path) {
                        let path_str = rel_path.to_string_lossy().replace('\\', "/");
                        match index.delete_entities_under(&path_str).await {
                            Ok(n) if n > 0 => {
                                tracing::debug!(path = %path_str, count = n, "pruned index after directory removal");
                            }
                            Ok(_) => {}
                            Err(e) => {
                                tracing::error!(path = %path_str, error = %e, "failed to prune index after directory removal");
                            }
                        }
                    }
                }
                WatchEvent::DirectoryChanged(abs_path) => {
                    match reindex_subtree(&root, &index, &abs_path).await {
                        Ok(n) if n > 0 => {
                            tracing::debug!(path = %abs_path.display(), count = n, "reindexed directory subtree after create/rename");
                        }
                        Ok(_) => {}
                        Err(e) => {
                            tracing::error!(path = %abs_path.display(), error = %e, "failed to reindex directory subtree");
                        }
                    }
                }
            }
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
