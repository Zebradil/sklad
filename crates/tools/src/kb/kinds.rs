//! `kb_kinds` — enumerate the entity kinds a client may pass to `kb_list`
//! (and filter on in `kb_search`). The kind set is otherwise only visible in
//! the `kb_list` input schema; this tool returns it with human descriptions.

use kbmcp_domain::entity::Kind;
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use serde::Serialize;

use crate::error;

#[derive(Serialize)]
struct KindInfo {
    /// Canonical value to pass as `kb_list`'s `kind` argument.
    name: &'static str,
    /// One-line human description of what lives under this kind.
    description: &'static str,
}

#[derive(Serialize)]
struct KindsResponse {
    kinds: Vec<KindInfo>,
}

/// MCP-facing copy describing each kind.
fn describe(kind: Kind) -> &'static str {
    match kind {
        Kind::Project => {
            "A project: `projects/<slug>.md`, or `projects/<slug>/index.md` once it has its own folder."
        }
        Kind::Task => "A task, typically owned by a project.",
        Kind::Person => "A person record.",
        Kind::Area => "An area of responsibility: `areas/<slug>.md` or `areas/<slug>/index.md`.",
        Kind::Page => {
            "A supporting note inside a project or area folder; its owner is the folder's `index.md`."
        }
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
        })
        .collect();
    let value = serde_json::to_value(&KindsResponse { kinds }).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}
