//! kbmcp-auth — placeholder. Sub-plan 03 ships bearer-token storage + scope
//! enforcement; sub-plan 09 layers OAuth 2.1 resource-server validation on top.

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
