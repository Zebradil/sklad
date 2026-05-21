//! Shared scaffolding for v1 mutating tools.

pub mod context;
pub mod id;
pub mod response;
pub mod task_edit;

pub use context::WriteCtx;
pub use response::{WriteResult, map_write_error};
