//! The vault walk: every markdown document under a root.

use std::path::Path;

use ignore::WalkBuilder;
use ignore::gitignore::{Gitignore, GitignoreBuilder};

use crate::document::{Document, Error};
use crate::link::VaultIndex;

pub struct Vault;

/// The result of a walk. One unreadable file never hides the rest.
#[derive(Debug, Default)]
pub struct Walk {
    /// The markdown files that parsed, sorted by path.
    pub documents: Vec<Document>,
    /// Vault-relative paths of every walked file, markdown or not, sorted.
    pub files: Vec<String>,
    pub errors: Vec<Error>,
}

impl Walk {
    pub fn index(&self) -> VaultIndex {
        VaultIndex::new(self.files.iter().map(String::as_str))
    }
}

impl Vault {
    /// Walks every file under `root` and parses the `*.md` ones. Skips
    /// hidden entries (so `.git/` and `.kb/`), what the vault's own
    /// `.gitignore` files ignore, and paths matching `exclude`:
    /// gitignore-style globs relative to `root`, such as `archive/` or
    /// `**/drafts/*.md`. Symlinks are not followed.
    pub fn walk(root: &Path, exclude: &[&str]) -> Walk {
        let mut walk = Walk::default();
        let mut builder = GitignoreBuilder::new(root);
        for glob in exclude {
            if let Err(e) = builder.add_line(None, glob) {
                walk.errors.push(e.into());
            }
        }
        let excluded = builder.build().unwrap_or_else(|e| {
            walk.errors.push(e.into());
            Gitignore::empty()
        });

        // Only `.gitignore` files inside the vault count. Ignore files above
        // the root, `.ignore`, `.git/info/exclude` and the user's global
        // excludes differ per machine or clone, and the walk must not.
        let entries = WalkBuilder::new(root)
            .parents(false)
            .ignore(false)
            .git_global(false)
            .git_exclude(false)
            .require_git(false)
            .filter_entry(move |entry| {
                let is_dir = entry.file_type().is_some_and(|t| t.is_dir());
                entry.depth() == 0 || !excluded.matched(entry.path(), is_dir).is_ignore()
            })
            .build();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    walk.errors.push(e.into());
                    continue;
                }
            };
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let path = entry.path();
            let Some(rel) = path
                .strip_prefix(root)
                .ok()
                .and_then(Path::to_str)
                .map(|p| p.replace(std::path::MAIN_SEPARATOR, "/"))
            else {
                walk.errors.push(Error::NonUtf8Path {
                    path: path.to_owned(),
                });
                continue;
            };
            if path.extension().is_some_and(|ext| ext == "md") {
                match Document::load(root, &rel) {
                    Ok(doc) => walk.documents.push(doc),
                    Err(e) => walk.errors.push(e),
                }
            }
            walk.files.push(rel);
        }
        walk.documents.sort_by(|a, b| a.path.cmp(&b.path));
        walk.files.sort();
        walk
    }
}
