//! Shared scaffolding for the mutating tools.

pub mod context;
pub mod response;

pub use context::WriteCtx;
pub use response::{WriteResult, map_write_error};

use rmcp::ErrorData;
use sklad_core::{Document, resolve};
use sklad_framework::{NewError, NewFile, NewOptions, Violation};
use sklad_storage::kb::Snapshot;

/// The file `sklad new <name> <title>` would write (plan 12 §4), as a tool
/// error when the definition refuses it.
pub fn new_unit(
    s: &Snapshot,
    name: &str,
    title: &str,
    opts: &NewOptions,
) -> Result<NewFile, ErrorData> {
    s.framework
        .new_unit(name, title, opts, &s.files)
        .map_err(new_error)
}

pub fn new_error(e: NewError) -> ErrorData {
    let field = match e {
        NewError::Unknown(_) => {
            return crate::error::invalid_args(
                "kind",
                &format!("{e}; call kb_kinds for the kinds the definition names"),
            );
        }
        NewError::PathRequired(_) | NewError::Unclassified(_) => "path",
        NewError::Set { .. } => "set",
        NewError::Unbound(_) => "bind",
        NewError::Exists(_) | NewError::Invalid(_) => "title",
    };
    crate::error::invalid_args(field, &e.to_string())
}

/// "Now" in the server's configured time zone, UTC when it does not resolve.
pub fn now_in(tz: &str) -> jiff::ZonedDateTime {
    let now = jiff::ZonedDateTime::now();
    now.in_tz(tz)
        .unwrap_or_else(|_| now.with_time_zone(jiff::tz::TimeZone::UTC))
}

/// The `sklad check` violations of `path` if it held `content`, with the rest
/// of the vault as `s` has it. Empty for a file that is not markdown.
pub fn check(s: &Snapshot, path: &str, content: &str) -> Vec<Violation> {
    if !path.ends_with(".md") {
        return Vec::new();
    }
    let Ok(doc) = Document::parse(path, content.as_bytes()) else {
        return Vec::new();
    };
    // Anchor checks need the documents this one links to; nothing else does.
    let targets: Vec<Document> = doc
        .links
        .iter()
        .filter_map(|l| resolve(path, l, &s.vault).ok())
        .filter(|r| r.path != path)
        .filter_map(|r| s.doc(&r.path).cloned())
        .collect();
    let mut files = s.files.clone();
    if let Err(i) = files.binary_search_by(|f| f.as_str().cmp(path)) {
        files.insert(i, path.to_owned());
    }
    let mut docs = vec![doc];
    docs.extend(targets);
    s.framework
        .check(&docs, &files)
        .into_iter()
        .filter(|v| v.path == path)
        .collect()
}
