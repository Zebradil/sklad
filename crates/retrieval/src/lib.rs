//! Framework-agnostic retrieval over core documents (plan 13): section-level
//! search, frontmatter filters, and the link graph. Never names a kind.

mod filter;
mod index;
mod text;

use kbmcp_core::Op;

pub use index::{
    Direction, DocRow, InLink, Index, LinkResult, Neighbour, OutLink, RelatedHit, SearchQuery,
    SectionHit, SortKey, Stats,
};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("invalid glob {glob:?}: {message}")]
    Glob { glob: String, message: String },
    #[error("invalid filter on `{key}` {}: {message}", op_name(*.op))]
    Value {
        key: String,
        op: Op,
        message: &'static str,
    },
    #[error("no document at {0}")]
    NotFound(String),
}

fn op_name(op: Op) -> &'static str {
    match op {
        Op::Eq => "eq",
        Op::In => "in",
        Op::Nin => "nin",
        Op::Exists => "exists",
        Op::Lt => "lt",
        Op::Lte => "lte",
        Op::Gt => "gt",
        Op::Gte => "gte",
    }
}
