pub mod backlinks;
pub mod diff_preview;
pub mod get;
pub mod git_log;
pub mod health;
pub mod kinds;
pub mod list;
pub mod related;
pub mod search;

use kbmcp_storage::index::{EntityRow, Index, ListFilters};

/// Page through every indexed entity (no kind filter), returning all rows.
/// Used by the whole-KB scans (`kb_backlinks`, `kb_related`). For a v1
/// single-user KB the entity count is small enough to materialize fully.
pub(crate) async fn collect_all_entities(index: &Index) -> Result<Vec<EntityRow>, String> {
    const PAGE: i64 = 500;
    let filters = ListFilters::default();
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = index
            .list_entities_in(&[], &filters, cursor.as_deref(), PAGE)
            .await
            .map_err(|e| e.to_string())?;
        out.extend(page.items);
        match page.next_cursor {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    Ok(out)
}
