pub mod entity;
pub mod frontmatter;
pub mod path;
pub mod policy;
pub mod slug;
pub mod tasks;
pub mod templates;

pub use entity::{Entity, Kind};
pub use frontmatter::Frontmatter;
pub use tasks::TaskLine;

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
