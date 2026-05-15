//! kbmcp-storage — placeholder. Sub-plan 04 builds the SQLite/FTS5 index and
//! `notify` watcher; sub-plan 06 adds the atomic-write + git2 commit pipeline.

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_non_empty() {
        assert!(!version().is_empty());
    }
}
