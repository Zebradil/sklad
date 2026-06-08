pub mod bootstrap;
pub mod diff;
pub mod fs;
pub mod git;
pub mod index;
pub mod reindex;
pub mod watcher;
pub mod write;

use std::path::Path;
use std::time::SystemTime;

use kbmcp_domain::entity::{Entity, Kind};
use kbmcp_domain::frontmatter;
use kbmcp_domain::path;
use kbmcp_domain::tasks;

use crate::fs::Root;

/// True when a [`parse_file`] error is just "this path isn't a KB entity"
/// (e.g. a root-level `README.md`/`CLAUDE.md`). Callers that scan arbitrary
/// files — the watcher and reindexer — use this to skip such paths quietly
/// instead of logging a warning on every pass.
pub fn is_unrecognized_path(err: &anyhow::Error) -> bool {
    matches!(
        err.downcast_ref::<path::PathError>(),
        Some(path::PathError::Unrecognized(_))
    )
}

/// File mtime as whole epoch seconds — the resolution the index persists in
/// `entities.mtime`. Returns `None` when the path is missing or its mtime is
/// unreadable. The watcher and subtree reindex use this to skip re-parsing a
/// file whose on-disk mtime already matches the indexed row, so spurious
/// filesystem events (e.g. attribute-only `IN_ATTRIB` notifications some
/// volumes emit) don't trigger redundant parse + upsert work.
pub fn fs_mtime_secs(path: &Path) -> Option<i64> {
    let mtime = path.metadata().and_then(|m| m.modified()).ok()?;
    mtime
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)
}

pub fn parse_file(
    root: &Root,
    abs_path: &Path,
    rel_path: &Path,
) -> anyhow::Result<(Entity, Vec<tasks::TaskLine>)> {
    let (content, blob_sha) = root.read_with_sha(abs_path)?;

    let (kind, slug) = path::classify(rel_path)
        // Preserve the typed PathError in the chain so callers can tell an
        // expected "not a KB entity" skip apart from a real parse failure
        // (see `is_unrecognized_path`).
        .map_err(|e| {
            anyhow::Error::new(e).context(format!("cannot classify {}", rel_path.display()))
        })?;

    if kind == Kind::Template {
        // Index templates but don't parse tasks from them
        let (fm, body) = frontmatter::parse(&content)?;
        let mtime = abs_path
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);

        return Ok((
            Entity {
                path: rel_path.to_path_buf(),
                kind,
                slug,
                frontmatter: fm,
                body,
                mtime,
                blob_sha,
            },
            vec![],
        ));
    }

    let (fm, body) = frontmatter::parse(&content)?;

    let mtime = abs_path
        .metadata()
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);

    let path_str = rel_path.to_string_lossy().replace('\\', "/");
    let fm_line_count = content[..content.len() - body.len()].lines().count();
    let mut task_lines = Vec::new();
    for (i, line) in body.lines().enumerate() {
        if let Some(mut task) = tasks::parse_line(line) {
            task.file_path = path_str.clone();
            task.line_no = fm_line_count + i + 1;
            task_lines.push(task);
        }
    }

    let entity = Entity {
        path: rel_path.to_path_buf(),
        kind,
        slug,
        frontmatter: fm,
        body,
        mtime,
        blob_sha,
    };

    Ok((entity, task_lines))
}
