use std::path::PathBuf;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::frontmatter::Frontmatter;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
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

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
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
        };
        f.write_str(s)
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
