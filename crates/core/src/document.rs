//! A parsed markdown file: the only input framework and retrieval share.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use sha1::{Digest, Sha1};

use crate::link::Link;
use crate::markdown::{self, Checkbox, Section};
use crate::{frontmatter, markdown::slug};

#[derive(Debug, Clone, PartialEq)]
pub struct Document {
    /// Vault-relative, `/`-separated.
    pub path: String,
    /// Top-level frontmatter keys. Empty when there is no frontmatter or it
    /// failed to parse.
    pub frontmatter: Map<String, Value>,
    pub frontmatter_error: Option<FrontmatterError>,
    /// The first H1, else a string `title` in the frontmatter, else the file
    /// stem.
    pub title: String,
    /// In document order. Never empty.
    pub sections: Vec<Section>,
    /// In document order.
    pub links: Vec<Link>,
    pub checkboxes: Vec<Checkbox>,
    /// Git blob SHA-1 of `raw`, lowercase hex.
    pub blob_sha: String,
    /// The file content. Byte ranges and line numbers refer to it.
    pub raw: String,
}

/// Invalid frontmatter. The document still parses, with no frontmatter.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{path}:{line}: invalid frontmatter: {message}")]
pub struct FrontmatterError {
    pub path: String,
    /// 1-based, in file coordinates.
    pub line: usize,
    pub message: String,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{path}:{line}: not valid UTF-8")]
    Utf8 { path: String, line: usize },
    #[error("{}: path is not valid UTF-8", path.display())]
    NonUtf8Path { path: PathBuf },
    #[error(transparent)]
    Walk(#[from] ignore::Error),
}

impl Document {
    /// Parses a file's bytes. `path` is vault-relative with `/` separators.
    /// Fails only when the bytes are not UTF-8.
    pub fn parse(path: &str, bytes: &[u8]) -> Result<Self, Error> {
        let raw = std::str::from_utf8(bytes).map_err(|e| Error::Utf8 {
            path: path.to_owned(),
            line: 1 + bytes[..e.valid_up_to()]
                .iter()
                .filter(|&&b| b == b'\n')
                .count(),
        })?;
        let split = frontmatter::split(raw);
        let parsed = match split.yaml {
            Some(yaml) => frontmatter::parse(yaml).map(Some),
            None if split.unclosed => Err((
                1,
                "unclosed: no `---` line ends the block, so the file is read as markdown"
                    .to_owned(),
            )),
            None => Ok(None),
        };
        let (frontmatter, frontmatter_error) = match parsed {
            Ok(map) => (map.unwrap_or_default(), None),
            Err((line, message)) => {
                let error = FrontmatterError {
                    path: path.to_owned(),
                    line,
                    message,
                };
                (Map::new(), Some(error))
            }
        };
        let body = markdown::parse(raw, split.body_start);
        let title = body
            .h1
            .or_else(|| {
                frontmatter
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| {
                let name = path.rsplit('/').next().unwrap_or(path);
                name.strip_suffix(".md").unwrap_or(name).to_owned()
            });
        Ok(Self {
            path: path.to_owned(),
            frontmatter,
            frontmatter_error,
            title,
            sections: body.sections,
            links: body.links,
            checkboxes: body.checkboxes,
            blob_sha: blob_sha(bytes),
            raw: raw.to_owned(),
        })
    }

    /// Reads and parses `root/path`.
    pub fn load(root: &Path, path: &str) -> Result<Self, Error> {
        let file = root.join(path);
        let bytes = std::fs::read(&file).map_err(|source| Error::Io { path: file, source })?;
        Self::parse(path, &bytes)
    }

    /// The section's markdown source, heading line included.
    pub fn section_text(&self, section: &Section) -> &str {
        self.raw.get(section.bytes.clone()).unwrap_or_default()
    }

    /// The index of the section a link anchor points at: an exact slug match
    /// (`#setup-1`), else the slug of heading text (`[[note#Setup]]`).
    pub fn section_for_anchor(&self, anchor: &str) -> Option<usize> {
        let find = |a: &str| {
            self.sections
                .iter()
                .position(|s| s.anchor.as_deref() == Some(a))
        };
        find(anchor).or_else(|| find(&slug(anchor)))
    }
}

fn blob_sha(bytes: &[u8]) -> String {
    let mut hasher = Sha1::new();
    hasher.update(format!("blob {}\0", bytes.len()).as_bytes());
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn doc(src: &str) -> Document {
        Document::parse("notes/some-note.md", src.as_bytes()).unwrap()
    }

    #[test]
    fn blob_sha_matches_git() {
        // `printf 'hello\n' | git hash-object --stdin`
        assert_eq!(
            doc("hello\n").blob_sha,
            "ce013625030ba8dba906f756967f9e9ca394464a"
        );
        assert_eq!(doc("").blob_sha, "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391");
    }

    #[test]
    fn frontmatter_sections_and_title() {
        let d = doc("---\nstatus: active\ncreated: 2026-05-14\n---\n\n# Some Note\n\nBody.\n");
        assert_eq!(
            Value::Object(d.frontmatter.clone()),
            json!({"status": "active", "created": "2026-05-14"})
        );
        assert_eq!(d.frontmatter_error, None);
        assert_eq!(d.title, "Some Note");
        assert_eq!(d.sections.len(), 1);
        assert_eq!(d.sections[0].line_start, 6);
        assert_eq!(d.section_text(&d.sections[0]), "# Some Note\n\nBody.\n");
    }

    #[test]
    fn title_falls_back_to_frontmatter_then_stem() {
        assert_eq!(
            doc("---\ntitle: From FM\n---\n## Not H1\n").title,
            "From FM"
        );
        assert_eq!(doc("## Not H1\n").title, "some-note");
        assert_eq!(doc("## Two\n# Later H1\n").title, "Later H1");
    }

    #[test]
    fn no_frontmatter_and_frontmatter_only() {
        let d = doc("plain text\n");
        assert!(d.frontmatter.is_empty());
        assert_eq!(d.sections[0].plain(), "plain text");

        let d = doc("---\na: 1\n---\n");
        assert_eq!(d.frontmatter["a"], json!(1));
        assert_eq!(d.sections.len(), 1);
        assert_eq!(d.sections[0].bytes, 13..13);
        assert_eq!(d.sections[0].plain(), "");
    }

    #[test]
    fn bad_frontmatter_is_reported_not_fatal() {
        let d = doc("---\na: 1\nb: [unclosed\n---\n# T\n");
        let err = d.frontmatter_error.unwrap();
        assert_eq!((err.path.as_str(), err.line), ("notes/some-note.md", 4));
        assert!(d.frontmatter.is_empty());
        assert_eq!(d.title, "T");
    }

    #[test]
    fn bom_and_crlf() {
        let d = doc("\u{feff}---\r\ntags: [a]\r\n---\r\n# Title\r\n\r\ntext [x](x.md)\r\n");
        assert_eq!(d.frontmatter["tags"], json!(["a"]));
        assert_eq!(d.title, "Title");
        assert_eq!((d.sections[0].line_start, d.sections[0].line_end), (4, 6));
        assert_eq!(d.sections[0].plain(), "text x");
        assert_eq!(d.links[0].line, 6);
        assert!(d.section_text(&d.sections[0]).starts_with("# Title"));
    }

    #[test]
    fn unclosed_frontmatter_is_reported_and_read_as_markdown() {
        let d = doc("---\ntitle: X\n\n# H\n");
        let err = d.frontmatter_error.unwrap();
        assert_eq!(err.line, 1);
        assert!(err.message.starts_with("unclosed"), "{}", err.message);
        assert!(d.frontmatter.is_empty());
        assert_eq!(d.sections[0].line_start, 1);
        assert_eq!(d.sections[0].plain(), "title: X");
        assert_eq!(d.title, "H");
    }

    #[test]
    fn invalid_utf8_is_an_error_with_line() {
        let err = Document::parse("x.md", b"ok\n\xff\n").unwrap_err();
        assert!(matches!(err, Error::Utf8 { line: 2, .. }), "{err}");
    }

    #[test]
    fn anchors_resolve_by_slug_or_heading_text() {
        let d = doc("# Top\n## Set Up\n## Set Up\n");
        assert_eq!(d.section_for_anchor("set-up-1"), Some(2));
        assert_eq!(d.section_for_anchor("Set Up"), Some(1));
        assert_eq!(d.section_for_anchor("missing"), None);
    }
}
