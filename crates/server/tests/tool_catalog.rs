//! CI gate: every registered tool name must appear as a heading entry in
//! `docs/src/content/docs/reference/mcp-tools.md`. If you add a tool to `SkladHandler` and forget the
//! doc, this test fails.

use std::path::PathBuf;

fn registered_tool_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = Vec::new();
    names.extend(sklad_tools::READ_TOOLS.iter().copied());
    names.extend(sklad_tools::WRITE_TOOLS.iter().copied());
    names.extend(sklad_tools::ADMIN_TOOLS.iter().copied());
    names
}

fn catalog_path() -> PathBuf {
    // Tests run from the crate root (crates/server).
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/src/content/docs/reference/mcp-tools.md")
}

#[test]
fn every_registered_tool_has_a_catalog_entry() {
    let catalog = std::fs::read_to_string(catalog_path())
        .expect("docs/src/content/docs/reference/mcp-tools.md must exist");

    let names = registered_tool_names();
    assert!(!names.is_empty(), "registered tool list is empty");

    let mut missing: Vec<&str> = Vec::new();
    for name in &names {
        if !catalog.contains(&format!("### `{name}`")) {
            missing.push(name);
        }
    }

    assert!(
        missing.is_empty(),
        "tools missing from docs/src/content/docs/reference/mcp-tools.md: {missing:?}"
    );
}

#[test]
fn catalog_total_matches_registry() {
    let catalog = std::fs::read_to_string(catalog_path()).unwrap();
    let names = registered_tool_names();
    // The doc states the totals at the bottom — keep it accurate.
    let footer = format!("= **{} tools**", names.len());
    assert!(
        catalog.contains(&footer),
        "docs/src/content/docs/reference/mcp-tools.md footer total must be `{footer}` (registry has {} tools)",
        names.len()
    );
}
