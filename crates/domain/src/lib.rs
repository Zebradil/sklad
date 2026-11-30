pub mod frontmatter;

pub use frontmatter::Frontmatter;

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
