//! Tool stubs registered for schema honesty. Every entry returns
//! `-32000 not_implemented` with structured data describing the planned phase.

use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::write::response::not_implemented;

/// One stub argument type for every stubbed tool — empty `{}`. Each tool gets
/// its own type alias so the schema names stay distinct.
macro_rules! stub_args {
    ($name:ident) => {
        #[derive(Debug, Default, Clone, Deserialize, JsonSchema)]
        #[serde(deny_unknown_fields)]
        pub struct $name {}
    };
}

stub_args!(AreasCreateArgs);
stub_args!(AreasUpdateStatusArgs);
stub_args!(AreasAppendNoteArgs);
stub_args!(ReferenceCreateArgs);
stub_args!(ReferenceAppendNoteArgs);
stub_args!(TasksMoveArgs);
stub_args!(KbBacklinksArgs);
stub_args!(KbRelatedArgs);
stub_args!(KbGitLogArgs);
stub_args!(KbDiffPreviewArgs);
stub_args!(ArchiveMoveArgs);
stub_args!(ArchiveRestoreArgs);

pub fn run_stub(tool: &'static str) -> Result<CallToolResult, ErrorData> {
    let phase = STUB_TOOLS
        .iter()
        .find(|(name, _)| *name == tool)
        .map(|(_, phase)| *phase)
        .unwrap_or("post-launch");
    Err(not_implemented(tool, phase))
}

/// List of (tool_name, planned_phase) pairs for the startup log + docs.
pub const STUB_TOOLS: &[(&str, &str)] = &[
    ("areas_create", "post-launch"),
    ("areas_update_status", "post-launch"),
    ("areas_append_note", "post-launch"),
    ("reference_create", "post-launch"),
    ("reference_append_note", "post-launch"),
    ("tasks_move", "post-launch"),
    ("kb_backlinks", "post-launch"),
    ("kb_related", "post-launch"),
    ("kb_git_log", "post-launch"),
    ("kb_diff_preview", "post-launch"),
    ("archive_move", "post-launch"),
    ("archive_restore", "post-launch"),
];
