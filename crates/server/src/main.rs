fn main() {
    println!("kb-mcp v{}", env!("CARGO_PKG_VERSION"));
}

#[cfg(test)]
mod tests {
    #[test]
    fn version_env_is_present() {
        assert!(!env!("CARGO_PKG_VERSION").is_empty());
    }
}
