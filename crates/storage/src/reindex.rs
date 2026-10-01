use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use ignore::WalkBuilder;

use crate::fs::Root;
use crate::index::{Index, Stats};
use crate::parse_file;

fn walk_filter(e: &ignore::DirEntry) -> bool {
    if e.depth() == 0 {
        return true; // never reject the walk root itself
    }
    let name = e.file_name().to_string_lossy();
    !matches!(
        name.as_ref(),
        ".git" | ".obsidian" | ".trash" | "node_modules"
    ) && !name.starts_with('.')
}

/// Vault-relative paths of every `.md` file under `root`, sorted, with `/`
/// separators. Skips the same hidden and tooling directories as reindexing.
pub fn markdown_pages(root: &Path) -> Vec<String> {
    let mut pages: Vec<String> = WalkBuilder::new(root)
        .filter_entry(walk_filter)
        .build()
        .filter_map(Result::ok)
        .filter(|e| e.path().is_file() && e.path().extension().is_some_and(|ext| ext == "md"))
        .filter_map(|e| {
            let rel = e.path().strip_prefix(root).ok()?;
            Some(rel.to_string_lossy().replace('\\', "/"))
        })
        .collect();
    pages.sort();
    pages
}

pub async fn full_reindex(root: &Root, index: &Index) -> anyhow::Result<Stats> {
    let start = Instant::now();
    let root_path = root.path().to_path_buf();

    let (paths, had_traversal_error): (Vec<(PathBuf, PathBuf)>, bool) =
        tokio::task::spawn_blocking(move || {
            let mut paths = Vec::new();
            let mut had_error = false;
            let walker = WalkBuilder::new(&root_path)
                .filter_entry(walk_filter)
                .build();

            for result in walker {
                match result {
                    Ok(entry) => {
                        let path = entry.path().to_path_buf();
                        if path.is_file() && path.extension().is_some_and(|ext| ext == "md")
                            && let Ok(rel) = path.strip_prefix(&root_path) {
                                paths.push((path.clone(), rel.to_path_buf()));
                            }
                    }
                    Err(e) => {
                        had_error = true;
                        tracing::warn!(error = %e, "traversal error during reindex, some files may be missing");
                    }
                }
            }
            (paths, had_error)
        })
        .await?;

    // Collect all on-disk paths before parsing so a transient parse failure
    // doesn't cause a valid file's index entry to be pruned.
    let all_disk_paths: HashSet<String> = paths
        .iter()
        .map(|(_, rel_path)| rel_path.to_string_lossy().replace('\\', "/"))
        .collect();

    let mut entity_count = 0usize;
    let mut task_count = 0usize;

    for (abs_path, rel_path) in &paths {
        match parse_file(root, abs_path, rel_path) {
            Ok((entity, tasks)) => {
                index.upsert_entity(&entity, &tasks).await?;
                task_count += tasks.len();
                entity_count += 1;
            }
            Err(e) if crate::is_unrecognized_path(&e) => {
                tracing::trace!(path = %rel_path.display(), "skipping non-KB file during reindex");
            }
            Err(e) => {
                tracing::warn!(path = %rel_path.display(), error = %e, "skipping file during reindex");
            }
        }
    }

    // Remove index entries for files that no longer exist on disk.
    // Skip pruning if the walk had errors — the incomplete disk view could
    // cause valid entries to be mistakenly deleted.
    if had_traversal_error {
        tracing::warn!("skipping stale-entry pruning due to traversal errors");
    } else {
        let existing = index.all_entity_paths().await?;
        for path in existing {
            if !all_disk_paths.contains(&path) {
                index.delete_entity(&path).await?;
                tracing::info!(path = %path, "pruned stale index entry");
            }
        }
    }

    let duration = start.elapsed();
    tracing::info!(
        entities = entity_count,
        tasks = task_count,
        duration_ms = duration.as_millis() as u64,
        "indexed {entity_count} entities, {task_count} tasks in {:.2}s",
        duration.as_secs_f64(),
    );

    Ok(Stats {
        entities: entity_count,
        tasks: task_count,
    })
}

/// Walk `subtree_abs` and upsert every `.md` file found. Returns the number of files reindexed.
pub async fn reindex_subtree(
    root: &Root,
    index: &Index,
    subtree_abs: &Path,
) -> anyhow::Result<usize> {
    let root_path = root.path().to_path_buf();
    let subtree_abs = subtree_abs.to_path_buf();

    let paths: Vec<(PathBuf, PathBuf)> = tokio::task::spawn_blocking(move || {
        let mut paths = Vec::new();
        let walker = WalkBuilder::new(&subtree_abs)
            .filter_entry(walk_filter)
            .build();
        for result in walker {
            match result {
                Ok(entry) => {
                    let path = entry.path().to_path_buf();
                    if path.is_file()
                        && path.extension().is_some_and(|ext| ext == "md")
                        && let Ok(rel) = path.strip_prefix(&root_path)
                    {
                        paths.push((path.clone(), rel.to_path_buf()));
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "traversal error during subtree reindex");
                }
            }
        }
        paths
    })
    .await?;

    let mut count = 0usize;
    for (abs_path, rel_path) in &paths {
        // Skip files whose on-disk mtime already matches the indexed row. A
        // directory event re-walks the whole subtree, but unchanged files cost
        // only a stat + index lookup here instead of a full parse + upsert —
        // which keeps spurious directory notifications from re-indexing the KB.
        let path_key = rel_path.to_string_lossy().replace('\\', "/");
        if let Some(disk_mtime) = crate::fs_mtime_secs(abs_path)
            && matches!(index.entity_mtime(&path_key).await, Ok(Some(stored)) if stored == disk_mtime)
        {
            continue;
        }
        match parse_file(root, abs_path, rel_path) {
            Ok((entity, tasks)) => {
                index.upsert_entity(&entity, &tasks).await?;
                count += 1;
            }
            Err(e) if crate::is_unrecognized_path(&e) => {
                tracing::trace!(path = %rel_path.display(), "skipping non-KB file during subtree reindex");
            }
            Err(e) => {
                tracing::warn!(path = %rel_path.display(), error = %e, "failed to parse during subtree reindex");
            }
        }
    }
    Ok(count)
}
