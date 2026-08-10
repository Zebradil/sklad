//! Shared scaffolding for v1 mutating tools.

pub mod context;
pub mod id;
pub mod response;
pub mod task_edit;

pub use context::WriteCtx;
pub use response::{WriteResult, map_write_error};

/// Render a tag list as a YAML inline array (`[]` when empty), quoting each
/// tag via JSON so values with special characters round-trip safely. Shared
/// by the entity-create tools (`projects`, `areas`, `reference`, `people`).
pub fn format_tags(tags: &[String]) -> String {
    if tags.is_empty() {
        "[]".to_owned()
    } else {
        let quoted: Vec<String> = tags
            .iter()
            .map(|t| serde_json::to_string(t).unwrap_or_else(|_| format!("{t:?}")))
            .collect();
        format!("[{}]", quoted.join(", "))
    }
}

/// Force the caller's `tags` into a rendered template's frontmatter.
///
/// The template is what actually produces the file, so a KB template that
/// hardcodes `tags: []` — or omits the key — swallows the `tags` argument
/// without a word. A `tags:` line the template already filled in is left
/// alone: that is `{{tags}}` doing its job.
pub fn ensure_tags(body: &str, tags: &[String]) -> String {
    if tags.is_empty() {
        return body.to_owned();
    }
    let Some(rest) = body.strip_prefix("---\n") else {
        return body.to_owned();
    };
    let Some(end) = rest.find("\n---") else {
        return body.to_owned();
    };
    let block = &rest[..end];

    // `tags:` trailed by a block-style list is populated, just not inline.
    let is_empty_tags = |i: usize, line: &str| {
        let Some(value) = line.strip_prefix("tags:") else {
            return false;
        };
        match value.trim() {
            "[]" => true,
            "" => !block
                .lines()
                .nth(i + 1)
                .is_some_and(|next| next.starts_with(['-', ' ', '\t'])),
            _ => false,
        }
    };

    let tags_line = format!("tags: {}", format_tags(tags));
    let mut lines: Vec<&str> = block.lines().collect();
    match lines
        .iter()
        .enumerate()
        .find_map(|(i, l)| is_empty_tags(i, l).then_some(i))
    {
        Some(i) => lines[i] = &tags_line,
        None if lines.iter().any(|l| l.starts_with("tags:")) => return body.to_owned(),
        None => lines.insert(0, &tags_line),
    }
    format!("---\n{}{}", lines.join("\n"), &rest[end..])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags() -> Vec<String> {
        vec!["nix".to_owned(), "cli".to_owned()]
    }

    #[test]
    fn replaces_hardcoded_empty_list() {
        let out = ensure_tags("---\ntags: []\nsource:\n---\n\n# T\n", &tags());
        assert_eq!(out, "---\ntags: [\"nix\", \"cli\"]\nsource:\n---\n\n# T\n");
    }

    #[test]
    fn replaces_bare_key() {
        let out = ensure_tags("---\ntags:\nsource:\n---\n\n# T\n", &tags());
        assert!(out.contains("tags: [\"nix\", \"cli\"]\nsource:"), "{out}");
    }

    #[test]
    fn inserts_missing_key() {
        let out = ensure_tags("---\nsource:\n---\n\n# T\n", &tags());
        assert_eq!(out, "---\ntags: [\"nix\", \"cli\"]\nsource:\n---\n\n# T\n");
    }

    #[test]
    fn keeps_tags_the_template_already_filled_in() {
        let body = "---\ntags: [\"from-template\"]\n---\n\n# T\n";
        assert_eq!(ensure_tags(body, &tags()), body);
    }

    #[test]
    fn keeps_block_style_list() {
        let body = "---\ntags:\n- from-template\n---\n\n# T\n";
        assert_eq!(ensure_tags(body, &tags()), body);
    }

    #[test]
    fn no_tags_is_a_no_op() {
        let body = "---\ntags: []\n---\n\n# T\n";
        assert_eq!(ensure_tags(body, &[]), body);
    }

    #[test]
    fn body_without_frontmatter_is_untouched() {
        let body = "# T\n\nno frontmatter\n";
        assert_eq!(ensure_tags(body, &tags()), body);
    }
}
