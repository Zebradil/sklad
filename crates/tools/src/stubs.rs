//! Tool stubs registered for schema honesty.
//!
//! As of sub-plan 10 every previously-stubbed tool has a real implementation,
//! so this list is empty. The `STUB_TOOLS` symbol is retained because the
//! scope-mapping (`is_write_tool`) and the `tool_catalog` CI gate enumerate it;
//! future not-yet-implemented tools can be registered here again.

/// List of (tool_name, planned_phase) pairs for the startup log + docs.
pub const STUB_TOOLS: &[(&str, &str)] = &[];
