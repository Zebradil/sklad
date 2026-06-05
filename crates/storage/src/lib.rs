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

pub fn parse_file(
    root: &Root,
    abs_path: &Path,
    rel_path: &Path,
) -> anyhow::Result<(Entity, Vec<tasks::TaskLine>)> {
    let (content, blob_sha) = root.read_with_sha(abs_path)?;

    let (kind, slug) = match path::classify(rel_path) {
        Ok(v) => v,
        Err(e) => anyhow::bail!("cannot classify {}: {e}", rel_path.display()),
    };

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
