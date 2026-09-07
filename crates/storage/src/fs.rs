use std::path::{Path, PathBuf};

use sha1::{Digest, Sha1};

#[derive(Debug, thiserror::Error)]
pub enum PathError {
    #[error("path is outside the knowledge base root")]
    OutsideRoot,
    #[error("absolute paths from callers are rejected")]
    AbsolutePath,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct Root {
    path: PathBuf,
}

fn blob_sha(bytes: &[u8]) -> String {
    let header = format!("blob {}\0", bytes.len());
    let mut hasher = Sha1::new();
    hasher.update(header.as_bytes());
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

impl Root {
    pub fn new(path: PathBuf) -> std::io::Result<Self> {
        let path = path.canonicalize()?;
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn resolve(&self, rel: &str) -> Result<PathBuf, PathError> {
        let rel_path = Path::new(rel);
        if rel_path.is_absolute() {
            return Err(PathError::AbsolutePath);
        }

        for component in rel_path.components() {
            if let std::path::Component::ParentDir = component {
                return Err(PathError::OutsideRoot);
            }
        }

        let joined = self.path.join(rel_path);
        let canonical = joined.canonicalize()?;

        if !canonical.starts_with(&self.path) {
            return Err(PathError::OutsideRoot);
        }

        Ok(canonical)
    }

    /// Resolve a relative path for writing. Unlike [`Self::resolve`], the file
    /// itself need not exist — only the parent directory must exist and live
    /// under the root. Returns the would-be absolute path.
    pub fn resolve_for_write(&self, rel: &str) -> Result<PathBuf, PathError> {
        let rel_path = Path::new(rel);
        if rel_path.is_absolute() {
            return Err(PathError::AbsolutePath);
        }
        for component in rel_path.components() {
            if let std::path::Component::ParentDir = component {
                return Err(PathError::OutsideRoot);
            }
        }
        let joined = self.path.join(rel_path);

        // Canonicalize the parent and re-attach the file name; ensure the
        // canonical parent still lives under the root.
        let parent = joined.parent().ok_or(PathError::OutsideRoot)?.to_path_buf();
        let file_name = joined.file_name().ok_or(PathError::OutsideRoot)?.to_owned();

        let parent_canon = parent.canonicalize()?;
        if !parent_canon.starts_with(&self.path) {
            return Err(PathError::OutsideRoot);
        }
        Ok(parent_canon.join(file_name))
    }

    /// Resolve an extension-less vault path (`reference/nix/build-from-drv`)
    /// to the vault-relative Markdown file it names, or `None` when nothing
    /// inside the root matches. A directory-form entity resolves to its
    /// `index.md`. An explicit `.md` suffix is accepted and normalized away
    /// first, so `foo` and `foo.md` name the same page.
    ///
    /// Only `.md` targets can ever be produced, and every candidate goes
    /// through [`Self::resolve`], so traversal and symlink escape are
    /// rejected by the validation that already lives there.
    pub fn resolve_markdown(&self, rel: &str) -> Option<String> {
        let rel = rel.trim_matches('/');
        if rel.is_empty() {
            return None;
        }
        let base = rel.strip_suffix(".md").unwrap_or(rel);
        for candidate in [format!("{base}.md"), format!("{base}/index.md")] {
            if let Ok(abs) = self.resolve(&candidate) {
                if abs.is_file() {
                    return Some(candidate);
                }
            }
        }
        None
    }

    pub fn relative(&self, abs_path: &Path) -> Option<PathBuf> {
        abs_path.strip_prefix(&self.path).ok().map(PathBuf::from)
    }

    pub fn is_template(&self, path: &Path) -> bool {
        if let Some(rel) = self.relative(path) {
            rel.starts_with("templates")
        } else {
            false
        }
    }

    pub fn read(&self, path: &Path) -> Result<String, PathError> {
        let canonical = path.canonicalize()?;
        if !canonical.starts_with(&self.path) {
            return Err(PathError::OutsideRoot);
        }
        let content = std::fs::read_to_string(&canonical)?;
        Ok(content)
    }

    pub fn compute_blob_sha(&self, path: &Path) -> Result<String, PathError> {
        let canonical = path.canonicalize()?;
        if !canonical.starts_with(&self.path) {
            return Err(PathError::OutsideRoot);
        }
        let bytes = std::fs::read(&canonical)?;
        Ok(blob_sha(&bytes))
    }

    /// Read the file and compute the git blob SHA from the same bytes, avoiding TOCTOU races.
    pub fn read_with_sha(&self, path: &Path) -> Result<(String, String), PathError> {
        let canonical = path.canonicalize()?;
        if !canonical.starts_with(&self.path) {
            return Err(PathError::OutsideRoot);
        }
        let bytes = std::fs::read(&canonical)?;
        let content = String::from_utf8(bytes)
            .map_err(|e| PathError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))?;
        let sha = blob_sha(content.as_bytes());
        Ok((content, sha))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn setup() -> (TempDir, Root) {
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join("projects")).unwrap();
        fs::create_dir_all(dir.path().join("templates")).unwrap();
        fs::write(dir.path().join("projects/test.md"), "# Test").unwrap();
        fs::write(dir.path().join("templates/daily.md"), "# Daily").unwrap();
        let root = Root::new(dir.path().to_path_buf()).unwrap();
        (dir, root)
    }

    #[test]
    fn resolve_valid_path() {
        let (_dir, root) = setup();
        let resolved = root.resolve("projects/test.md").unwrap();
        assert!(resolved.ends_with("projects/test.md"));
    }

    #[test]
    fn resolve_rejects_traversal() {
        let (_dir, root) = setup();
        let result = root.resolve("../etc/passwd");
        assert!(matches!(result, Err(PathError::OutsideRoot)));
    }

    #[test]
    fn resolve_rejects_absolute() {
        let (_dir, root) = setup();
        let result = root.resolve("/etc/passwd");
        assert!(matches!(result, Err(PathError::AbsolutePath)));
    }

    #[test]
    fn resolve_markdown_forms() {
        let (dir, root) = setup();
        fs::create_dir_all(dir.path().join("projects/big")).unwrap();
        fs::write(dir.path().join("projects/big/index.md"), "# Big").unwrap();
        fs::write(dir.path().join("projects/notes.txt"), "plain").unwrap();

        assert_eq!(
            root.resolve_markdown("projects/test").as_deref(),
            Some("projects/test.md")
        );
        assert_eq!(
            root.resolve_markdown("projects/test.md").as_deref(),
            Some("projects/test.md")
        );
        assert_eq!(
            root.resolve_markdown("projects/big").as_deref(),
            Some("projects/big/index.md")
        );
        // Non-Markdown and traversal targets never resolve.
        assert_eq!(root.resolve_markdown("projects/notes.txt"), None);
        assert_eq!(root.resolve_markdown("../etc/passwd"), None);
        assert_eq!(root.resolve_markdown(""), None);
        assert_eq!(root.resolve_markdown("projects/missing"), None);
    }

    #[test]
    fn is_template() {
        let (_dir, root) = setup();
        assert!(root.is_template(&root.path().join("templates/daily.md")));
        assert!(!root.is_template(&root.path().join("projects/test.md")));
    }

    #[test]
    fn read_file() {
        let (dir, root) = setup();
        let content = root.read(&dir.path().join("projects/test.md")).unwrap();
        assert_eq!(content, "# Test");
    }

    #[test]
    fn blob_sha() {
        let (dir, root) = setup();
        let sha = root
            .compute_blob_sha(&dir.path().join("projects/test.md"))
            .unwrap();
        assert_eq!(sha.len(), 40);
    }
}
