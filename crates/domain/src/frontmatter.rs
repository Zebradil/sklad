use serde::{Deserialize, Deserializer, Serialize};

fn deserialize_string_lenient<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let value: Option<serde_norway::Value> = Option::deserialize(deserializer)?;
    match value {
        None => Ok(None),
        Some(serde_norway::Value::String(s)) => Ok(Some(s)),
        Some(serde_norway::Value::Number(n)) => Ok(Some(n.to_string())),
        Some(serde_norway::Value::Bool(b)) => Ok(Some(b.to_string())),
        Some(_) => Ok(None),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Frontmatter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_string_lenient"
    )]
    pub started: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_string_lenient"
    )]
    pub captured: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_string_lenient"
    )]
    pub birthday: Option<String>,
    #[serde(flatten)]
    pub extra: serde_norway::Mapping,
}

#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    #[error("invalid YAML frontmatter: {0}")]
    Yaml(#[from] serde_norway::Error),
}

pub fn parse(input: &str) -> Result<(Frontmatter, String), ParseError> {
    let Some(after_open) = input.strip_prefix("---") else {
        return Ok((Frontmatter::default(), input.to_owned()));
    };

    let after_open = after_open.strip_prefix('\n').unwrap_or(after_open);

    // Handle the empty-frontmatter case: "---\n---" where after stripping the
    // opening delimiter the closing "---" is immediately at position 0.
    if let Some(after_close) = after_open.strip_prefix("---")
        && (after_close.is_empty()
            || after_close.starts_with('\n')
            || after_close.starts_with('\r'))
    {
        let body = after_close.strip_prefix('\r').unwrap_or(after_close);
        let body = body.strip_prefix('\n').unwrap_or(body);
        return Ok((Frontmatter::default(), body.to_owned()));
    }

    // Scan for a closing delimiter line that is exactly "---" (no trailing content).
    let mut search_start = 0;
    let close_pos = loop {
        match after_open[search_start..].find("\n---") {
            None => return Ok((Frontmatter::default(), input.to_owned())),
            Some(rel) => {
                let abs = search_start + rel;
                let after_dashes = &after_open[abs + 4..]; // bytes after "\n---"
                if after_dashes.is_empty()
                    || after_dashes.starts_with('\n')
                    || after_dashes.starts_with('\r')
                {
                    break abs;
                }
                search_start = abs + 1;
            }
        }
    };

    let yaml_block = &after_open[..close_pos];
    let rest = &after_open[close_pos + 4..]; // skip "\n---"
    let body = rest.strip_prefix('\r').unwrap_or(rest);
    let body = body.strip_prefix('\n').unwrap_or(body);

    match serde_norway::from_str::<Frontmatter>(yaml_block) {
        Ok(fm) => Ok((fm, body.to_owned())),
        Err(_) => {
            // Template files or malformed frontmatter — frontmatter is dropped entirely
            Ok((Frontmatter::default(), body.to_owned()))
        }
    }
}

pub fn serialize(fm: &Frontmatter) -> Result<String, serde_norway::Error> {
    let yaml = serde_norway::to_string(fm)?;
    Ok(format!("---\n{yaml}---\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_basic_frontmatter() {
        let input = "---\nstatus: active\ntags: [rust, mcp]\nstarted: 2026-05-14\n---\n\n# Hello\n\nBody text.";
        let (fm, body) = parse(input).unwrap();
        assert_eq!(fm.status.as_deref(), Some("active"));
        assert_eq!(fm.tags, vec!["rust", "mcp"]);
        assert_eq!(fm.started.as_deref(), Some("2026-05-14"));
        assert!(body.contains("# Hello"));
    }

    #[test]
    fn parse_no_frontmatter() {
        let input = "# Just markdown\n\nNo frontmatter here.";
        let (fm, body) = parse(input).unwrap();
        assert_eq!(fm, Frontmatter::default());
        assert_eq!(body, input);
    }

    #[test]
    fn parse_preserves_extra_keys() {
        let input = "---\nstatus: active\ncustom_key: hello\nanother: 42\n---\nBody";
        let (fm, _body) = parse(input).unwrap();
        assert_eq!(fm.status.as_deref(), Some("active"));
        let custom = fm
            .extra
            .get(serde_norway::Value::String("custom_key".into()));
        assert_eq!(custom, Some(&serde_norway::Value::String("hello".into())));
    }

    #[test]
    fn parse_template_frontmatter() {
        let input = "---\nstarted: {{date}}\ncaptured: {{date}}T{{time}}\n---\nBody";
        let (fm, body) = parse(input).unwrap();
        assert_eq!(fm, Frontmatter::default());
        assert_eq!(body, "Body");
    }

    #[test]
    fn round_trip() {
        let input = "---\nstatus: active\ntags:\n- rust\n- mcp\nstarted: '2026-05-14'\n---\n";
        let (fm, _body) = parse(input).unwrap();
        let serialized = serialize(&fm).unwrap();
        let (fm2, _) = parse(&serialized).unwrap();
        assert_eq!(fm.status, fm2.status);
        assert_eq!(fm.tags, fm2.tags);
        assert_eq!(fm.started, fm2.started);
    }

    #[test]
    fn parse_empty_frontmatter_block() {
        let input = "---\n---\nBody text.";
        let (fm, body) = parse(input).unwrap();
        assert_eq!(fm, Frontmatter::default());
        assert_eq!(body, "Body text.");
    }

    #[test]
    fn parse_empty_frontmatter_no_body() {
        let input = "---\n---";
        let (fm, body) = parse(input).unwrap();
        assert_eq!(fm, Frontmatter::default());
        assert_eq!(body, "");
    }

    // serialize() re-emits canonical block YAML, so flow-style input like
    // `tags: [rust, mcp]` becomes `tags:\n- rust\n- mcp` on write-back.
    // Comments are also dropped. This is a known limitation: the serializer
    // preserves data fidelity but not formatting fidelity.
    #[test]
    fn serialize_normalizes_flow_style_to_block() {
        let flow_input = "---\nstatus: active\ntags: [rust, mcp]\nstarted: '2026-05-14'\n---\n";
        let (fm, _) = parse(flow_input).unwrap();
        let out = serialize(&fm).unwrap();
        // Values round-trip correctly
        let (fm2, _) = parse(&out).unwrap();
        assert_eq!(fm2.tags, vec!["rust", "mcp"]);
        assert_eq!(fm2.status.as_deref(), Some("active"));
        // But formatting is normalized to block style
        assert!(
            !out.contains("tags: ["),
            "flow-style is rewritten to block style"
        );
    }

    // Pins the exact bytes serialize() writes back to vault files, so a YAML
    // backend swap that changes key order, quoting, or indentation fails here.
    #[test]
    fn serialize_output_is_byte_stable() {
        let input = "---\nstatus: active\ntags: [rust, mcp]\nstarted: 2026-05-14\ncaptured: '2026-05-14T10:00'\nsource: https://example.com/a?b=c\nbirthday: 1990\nzeta: last\nalpha: 42\nflag: 'yes'\nratio: 0.5\nempty: null\nquoted: 'has: colon'\nnested:\n  inner: [1, two]\n  deep: {k: v}\nmultiline: |\n  line one\n  line two\n---\nBody";
        let (fm, _) = parse(input).unwrap();
        let out = serialize(&fm).unwrap();
        assert_eq!(
            out,
            "---\nstatus: active\ntags:\n- rust\n- mcp\nstarted: 2026-05-14\n\
             captured: 2026-05-14T10:00\nsource: https://example.com/a?b=c\n\
             birthday: '1990'\nzeta: last\nalpha: 42\nflag: yes\nratio: 0.5\n\
             empty: null\nquoted: 'has: colon'\nnested:\n  inner:\n  - 1\n  - two\n\
             \x20 deep:\n    k: v\nmultiline: |-\n  line one\n  line two\n---\n"
        );
    }
}
