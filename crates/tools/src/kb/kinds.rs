//! `kb.kinds` — enumerate the entity kinds a client may pass to `kb.list`
//! (and filter on in `kb.search`). The kind set is otherwise only visible in
//! the `kb.list` input schema; this tool returns it with human descriptions
//! and the alias-expansion each kind triggers.

use kbmcp_domain::entity::Kind;
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use serde::Serialize;

use crate::error;
use crate::kb::list::expand_kind_alias;

#[derive(Serialize)]
struct KindInfo {
    /// Canonical value to pass as `kb.list`'s `kind` argument.
    name: &'static str,
    /// One-line human description of what lives under this kind.
    description: &'static str,
    /// Underlying kinds matched when `name` is passed to `kb.list`. Differs
    /// from `[name]` only for the `project`/`area` aliases.
    expands_to: Vec<String>,
}

#[derive(Serialize)]
struct KindsResponse {
    kinds: Vec<KindInfo>,
}

/// MCP-facing copy describing each kind.
fn describe(kind: Kind) -> &'static str {
    match kind {
        Kind::Project => "An active project. Alias: also lists `project_dir` entities.",
        Kind::ProjectDir => "A directory-form project (project with its own folder of notes).",
        Kind::Task => "A task, typically owned by a project.",
        Kind::Person => "A person record.",
        Kind::Area => "An area of responsibility. Alias: also lists `area_dir` entities.",
        Kind::AreaDir => "A directory-form area (area with its own folder of notes).",
        Kind::Reference => "A reference / resource note.",
        Kind::Journal => "A dated journal entry.",
        Kind::Inbox => "An uncategorized inbox capture awaiting triage.",
        Kind::Template => "An entity template (excluded from normal indexing).",
    }
}

pub async fn run() -> Result<CallToolResult, ErrorData> {
    let kinds = Kind::ALL
        .iter()
        .map(|&kind| KindInfo {
            name: kind.as_str(),
            description: describe(kind),
            expands_to: expand_kind_alias(kind),
        })
        .collect();
    let value =
        serde_json::to_value(&KindsResponse { kinds }).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}
