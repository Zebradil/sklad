use std::path::PathBuf;
use std::time::SystemTime;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::frontmatter::Frontmatter;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Project,
    ProjectDir,
    Task,
    Person,
    Area,
    AreaDir,
    Reference,
    Journal,
    Inbox,
    Template,
}

impl Kind {
    /// Every kind, in canonical order. Single source of truth for callers that
    /// need to enumerate the kind space (e.g. the `kb_kinds` tool).
    pub const ALL: [Kind; 10] = [
        Kind::Project,
        Kind::ProjectDir,
        Kind::Task,
        Kind::Person,
        Kind::Area,
        Kind::AreaDir,
        Kind::Reference,
        Kind::Journal,
        Kind::Inbox,
        Kind::Template,
    ];

    /// Parse a canonical snake_case wire string into a `Kind`. Returns `None`
    /// for unrecognized values.
    pub fn from_wire(s: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.as_str() == s)
    }

    /// Canonical snake_case wire string for this kind.
    pub const fn as_str(self) -> &'static str {
        match self {
            Kind::Project => "project",
            Kind::ProjectDir => "project_dir",
            Kind::Task => "task",
            Kind::Person => "person",
            Kind::Area => "area",
            Kind::AreaDir => "area_dir",
            Kind::Reference => "reference",
            Kind::Journal => "journal",
            Kind::Inbox => "inbox",
            Kind::Template => "template",
        }
    }
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone)]
pub struct Entity {
    pub path: PathBuf,
    pub kind: Kind,
    pub slug: String,
    pub frontmatter: Frontmatter,
    pub body: String,
    pub mtime: SystemTime,
    pub blob_sha: String,
}
