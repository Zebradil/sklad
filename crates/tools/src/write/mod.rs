//! Shared scaffolding for v1 mutating tools.

pub mod context;
pub mod id;
pub mod response;
pub mod task_edit;

pub use context::WriteCtx;
pub use response::{WriteResult, map_write_error};

use std::path::Path;

use rmcp::ErrorData;

/// Vault path of project or area `slug` under `dir` (`projects`, `areas`):
/// the folder form's `index.md` when that folder exists, the single file
/// otherwise. The flag reports the folder form.
pub fn entry_path(root: &Path, dir: &str, slug: &str) -> (String, bool) {
    let index = format!("{dir}/{slug}/index.md");
    if root.join(&index).is_file() {
        (index, true)
    } else {
        (format!("{dir}/{slug}.md"), false)
    }
}

/// Refusal for archiving a folder-form project or area. The write pipeline
/// moves one Markdown file per commit; a folder also holds pages and often
/// non-Markdown files, and a partial move would split it across two trees.
///
/// ponytail: no folder archive; add a directory move to the pipeline when
/// archiving folder projects through MCP becomes routine.
pub fn folder_archive_unsupported(dir: &str, slug: &str) -> ErrorData {
    crate::error::invalid_args(
        "status",
        &format!(
            "{dir}/{slug}/ is a folder; archiving folders is not supported here. \
             Set status to done without archiving, or move the folder to archive/{dir}/ with git"
        ),
    )
}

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
    let Some((block, tail)) = split_frontmatter(body) else {
        return body.to_owned();
    };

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
    format!("---\n{}\n{tail}", lines.join("\n"))
}

/// Split `---`-delimited frontmatter into the block between the delimiters and
/// the rest of the file, starting at the closing `---`. `None` when the body
/// has no frontmatter; an empty block (`---\n---`) yields `("", "---…")`.
fn split_frontmatter(body: &str) -> Option<(&str, &str)> {
    let rest = body.strip_prefix("---\n")?;
    let end = if rest.starts_with("---") {
        0
    } else {
        rest.find("\n---")? + 1
    };
    Some((&rest[..end], &rest[end..]))
}

/// True when `template` carries a `{{name}}` placeholder (any inner spacing),
/// meaning the template routes that argument into the file itself and the
/// `ensure_*` helpers must keep their hands off.
pub fn has_placeholder(template: &str, name: &str) -> bool {
    template.split("{{").skip(1).any(|rest| {
        rest.split_once("}}")
            .is_some_and(|(var, _)| var.trim() == name)
    })
}

/// Force a caller-supplied scalar into a rendered template's frontmatter.
///
/// The body-side twin is [`ensure_section`]; both exist because
/// `Templates::render` only substitutes placeholders the template actually
/// contains, so an argument whose only route into the file is `{{key}}` is
/// dropped without a word when the user's template omits it. `value` is
/// written verbatim, so the caller owns YAML quoting. A key the template
/// already filled in is left alone, and a missing key is appended to the end
/// of the block.
///
/// Scalars only: `key` is matched at column 0, so an indented line inside a
/// block scalar never matches, but a multi-line value under `key:` is
/// mistaken for an empty one.
pub fn ensure_frontmatter_field(body: &str, key: &str, value: &str) -> String {
    if value.is_empty() {
        return body.to_owned();
    }
    let Some((block, tail)) = split_frontmatter(body) else {
        return body.to_owned();
    };

    let prefix = format!("{key}:");
    let new_line = format!("{key}: {value}");
    let mut lines: Vec<&str> = block.lines().collect();
    match lines.iter().position(|l| l.starts_with(&prefix)) {
        Some(i) if lines[i][prefix.len()..].trim().is_empty() => lines[i] = &new_line,
        Some(_) => return body.to_owned(),
        None => lines.push(&new_line),
    }
    format!("---\n{}\n{tail}", lines.join("\n"))
}

/// Force caller-supplied Markdown into a rendered template's body under the
/// first of `headings` the template carries, appending a `## {headings[0]}`
/// section when it carries none. The frontmatter-side twin is
/// [`ensure_frontmatter_field`].
///
/// Headings match case-insensitively, and aliases exist so the same spellings
/// the readers accept (`Goal`/`Goals`, see `structured.rs`) are recognised
/// here — matching a spelling the reader ignores would append a second
/// section the reader never reads. A section the template already filled in is
/// left alone. An empty checkbox (`- [ ]`), the placeholder line an Obsidian
/// task template leaves behind, counts as empty and is replaced rather than
/// kept above the real tasks.
pub fn ensure_section(body: &str, headings: &[&str], content: &str) -> String {
    let content = content.trim();
    if content.is_empty() {
        return body.to_owned();
    }
    let is_wanted = |l: &&str| {
        l.strip_prefix("## ")
            .is_some_and(|h| headings.iter().any(|w| h.trim().eq_ignore_ascii_case(w)))
    };
    let lines: Vec<&str> = body.lines().collect();
    let Some(start) = lines.iter().position(is_wanted) else {
        let trailing = if body.ends_with('\n') { "\n" } else { "" };
        return format!(
            "{}\n\n## {}\n\n{content}{trailing}",
            body.trim_end(),
            headings[0]
        );
    };
    let end = lines[start + 1..]
        .iter()
        .position(|l| l.starts_with("## "))
        .map_or(lines.len(), |i| start + 1 + i);

    let is_blank = |l: &&str| {
        let t = l.trim();
        t.is_empty() || matches!(t, "- [ ]" | "* [ ]")
    };
    if !lines[start + 1..end].iter().all(is_blank) {
        return body.to_owned();
    }

    let mut out: Vec<&str> = lines[..=start].to_vec();
    out.push("");
    out.extend(content.lines());
    if end < lines.len() {
        out.push("");
    }
    out.extend_from_slice(&lines[end..]);
    let trailing = if body.ends_with('\n') { "\n" } else { "" };
    format!("{}{trailing}", out.join("\n"))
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

    #[test]
    fn fills_an_empty_goal_section_the_template_left_behind() {
        let body = "---\ntags: []\n---\n\n# T\n\n## Goal\n\n## Tasks\n\n- [ ]\n\n## Notes\n";
        let out = ensure_section(body, &["Goal"], "ship v1");
        assert_eq!(
            out,
            "---\ntags: []\n---\n\n# T\n\n## Goal\n\nship v1\n\n## Tasks\n\n- [ ]\n\n## Notes\n"
        );
    }

    #[test]
    fn replaces_the_empty_checkbox_placeholder() {
        let body = "# T\n\n## Tasks\n\n- [ ]\n\n## Notes\n";
        let out = ensure_section(body, &["Tasks"], "- [ ] real task <!--id:abc-->");
        assert_eq!(
            out,
            "# T\n\n## Tasks\n\n- [ ] real task <!--id:abc-->\n\n## Notes\n"
        );
    }

    #[test]
    fn keeps_a_checked_task_the_template_wrote() {
        let body = "# T\n\n## Tasks\n\n- [x]\n\n## Notes\n";
        assert_eq!(ensure_section(body, &["Tasks"], "- [ ] real"), body);
    }

    #[test]
    fn keeps_a_section_the_template_already_filled_in() {
        let body = "# T\n\n## Goal\n\nfrom template\n\n## Notes\n";
        assert_eq!(ensure_section(body, &["Goal"], "ship v1"), body);
    }

    #[test]
    fn matches_an_alias_heading_the_reader_accepts() {
        let body = "# T\n\n## goals\n\n## Notes\n";
        assert_eq!(
            ensure_section(body, &["Goal", "Goals"], "ship v1"),
            "# T\n\n## goals\n\nship v1\n\n## Notes\n"
        );
    }

    #[test]
    fn a_sub_heading_does_not_end_the_section() {
        let body = "# T\n\n## Goal\n\n### Context\n\nfrom template\n\n## Notes\n";
        assert_eq!(ensure_section(body, &["Goal"], "ship v1"), body);
    }

    #[test]
    fn appends_a_missing_section() {
        let body = "# T\n\n## Notes\n";
        assert_eq!(
            ensure_section(body, &["Goal", "Goals"], "ship v1"),
            "# T\n\n## Notes\n\n## Goal\n\nship v1\n"
        );
    }

    #[test]
    fn appends_without_inventing_a_trailing_newline() {
        assert_eq!(
            ensure_section("# T", &["Goal"], "ship v1"),
            "# T\n\n## Goal\n\nship v1"
        );
    }

    #[test]
    fn fills_the_last_section_in_the_file() {
        let body = "# T\n\n## Goal\n";
        assert_eq!(
            ensure_section(body, &["Goal"], "ship v1"),
            "# T\n\n## Goal\n\nship v1\n"
        );
    }

    #[test]
    fn empty_content_is_a_no_op() {
        let body = "# T\n\n## Goal\n\n## Notes\n";
        assert_eq!(ensure_section(body, &["Goal"], "  \n "), body);
    }

    #[test]
    fn placeholder_detection_ignores_inner_spacing() {
        let t = "# {{ title }}\n\n## Goal\n\n{{goal}}\n";
        assert!(has_placeholder(t, "title"));
        assert!(has_placeholder(t, "goal"));
        assert!(!has_placeholder(t, "initial_tasks"));
        assert!(!has_placeholder("## Goal\n\n{{goal", "goal"));
    }

    #[test]
    fn frontmatter_field_fills_bare_key() {
        let out = ensure_frontmatter_field(
            "---\ntags: []\nbirthday:\n---\n\n# T\n",
            "birthday",
            "\"1990-01-02\"",
        );
        assert_eq!(out, "---\ntags: []\nbirthday: \"1990-01-02\"\n---\n\n# T\n");
    }

    #[test]
    fn frontmatter_field_inserts_missing_key() {
        let out =
            ensure_frontmatter_field("---\ntags: []\n---\n\n# T\n", "birthday", "\"1990-01-02\"");
        assert_eq!(out, "---\ntags: []\nbirthday: \"1990-01-02\"\n---\n\n# T\n");
    }

    #[test]
    fn frontmatter_field_fills_an_empty_block() {
        let out = ensure_frontmatter_field("---\n---\n\n# T\n", "birthday", "\"1990-01-02\"");
        assert_eq!(out, "---\nbirthday: \"1990-01-02\"\n---\n\n# T\n");
    }

    #[test]
    fn tags_fill_an_empty_frontmatter_block() {
        assert_eq!(
            ensure_tags("---\n---\n\n# T\n", &tags()),
            "---\ntags: [\"nix\", \"cli\"]\n---\n\n# T\n"
        );
    }

    #[test]
    fn frontmatter_field_keeps_a_value_the_template_set() {
        let body = "---\nbirthday: \"2000-01-01\"\n---\n\n# T\n";
        assert_eq!(
            ensure_frontmatter_field(body, "birthday", "\"1990-01-02\""),
            body
        );
    }

    #[test]
    fn frontmatter_field_empty_value_is_a_no_op() {
        let body = "---\ntags: []\n---\n\n# T\n";
        assert_eq!(ensure_frontmatter_field(body, "birthday", ""), body);
    }
}
