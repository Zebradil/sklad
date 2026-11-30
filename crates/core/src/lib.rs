//! Markdown dialect and vault I/O shared by every KB component (plan 11,
//! component 0). Knows nothing about kinds, task metadata, or search.

mod document;
pub mod filter;
mod frontmatter;
mod link;
mod markdown;
mod vault;

pub use document::{Document, Error, FrontmatterError};
pub use filter::{Filter, Op, Where};
pub use link::{Link, LinkKind, Resolved, Unresolved, VaultIndex, resolve, resolve_href};
pub use markdown::{Block, Checkbox, Section};
pub use vault::{Vault, Walk};
