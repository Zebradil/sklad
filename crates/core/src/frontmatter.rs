//! YAML frontmatter: the block between a leading `---` line and the next
//! `---` line, read as top-level keys with JSON values.

use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde_json::{Map, Value};

/// Where the frontmatter sits in a file.
pub(crate) struct Split<'a> {
    /// The YAML between the fences, if the file opens with a closed block.
    pub yaml: Option<&'a str>,
    /// Byte offset where the markdown body starts (after a BOM and the block).
    pub body_start: usize,
    /// The file opens with `---` but no line closes the block. The whole
    /// file is then the body.
    pub unclosed: bool,
}

pub(crate) fn split(raw: &str) -> Split<'_> {
    let start = if raw.starts_with('\u{feff}') { 3 } else { 0 };
    let none = Split {
        yaml: None,
        body_start: start,
        unclosed: false,
    };
    let mut lines = raw[start..].split_inclusive('\n').scan(start, |pos, line| {
        let at = *pos;
        *pos += line.len();
        Some((at, line))
    });
    let yaml_start = match lines.next() {
        Some((at, line)) if line.ends_with('\n') && line.trim_end() == "---" => at + line.len(),
        _ => return none,
    };
    for (at, line) in lines {
        if line.trim_end() == "---" {
            return Split {
                yaml: Some(&raw[yaml_start..at]),
                body_start: at + line.len(),
                unclosed: false,
            };
        }
    }
    Split {
        unclosed: true,
        ..none
    }
}

/// Parses the YAML block. On failure returns a 1-based file line and a
/// message whose own line numbers are file lines too.
pub(crate) fn parse(yaml: &str) -> Result<Map<String, Value>, (usize, String)> {
    // The opening fence is file line 1, so YAML line n is file line n + 1.
    static AT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r" at line (\d+) column (\d+)").expect("static pattern compiles")
    });
    let value: serde_norway::Value = serde_norway::from_str(yaml).map_err(|e| {
        let message = e.to_string();
        if let Some(line) = duplicate_key_line(yaml, &e, &message) {
            return (line + 1, AT.replace_all(&message, "").into_owned());
        }
        let message = AT.replace_all(&message, |c: &Captures| {
            let line = c[1].parse::<usize>().map_or(0, |l| l + 1);
            format!(" at line {line} column {}", &c[2])
        });
        (
            e.location().map_or(1, |l| l.line() + 1),
            message.into_owned(),
        )
    })?;
    match to_json(value) {
        Value::Object(map) => Ok(map),
        Value::Null => Ok(Map::new()),
        _ => Err((2, "expected a mapping of keys to values".to_owned())),
    }
}

/// serde_norway reports a duplicate key at the start of its mapping. The
/// repeated key is the second line holding that key at the same column.
fn duplicate_key_line(yaml: &str, err: &serde_norway::Error, message: &str) -> Option<usize> {
    let key = message
        .split_once("duplicate entry with key \"")?
        .1
        .rsplit_once('"')?
        .0;
    let location = err.location()?;
    let column = location.column().checked_sub(1)?;
    let holds_key = |line: &str| {
        line.get(column..).is_some_and(|rest| {
            [key.to_owned(), format!("\"{key}\""), format!("'{key}'")]
                .iter()
                .any(|k| {
                    rest.strip_prefix(k.as_str())
                        .is_some_and(|r| r.trim_start().starts_with(':'))
                })
        })
    };
    yaml.lines()
        .enumerate()
        .skip(location.line().checked_sub(1)?)
        .filter(|(_, line)| holds_key(line))
        .nth(1)
        .map(|(i, _)| i + 1)
}

/// Unquoted YAML dates are plain strings in serde_norway (YAML 1.2 core
/// schema), so `2026-05-14` arrives as `"2026-05-14"` with no extra work.
fn to_json(value: serde_norway::Value) -> Value {
    use serde_norway::Value as Y;
    match value {
        Y::Null => Value::Null,
        Y::Bool(b) => Value::Bool(b),
        Y::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.into()
            } else if let Some(u) = n.as_u64() {
                u.into()
            } else {
                n.as_f64()
                    .and_then(serde_json::Number::from_f64)
                    .map_or(Value::Null, Value::Number)
            }
        }
        Y::String(s) => Value::String(s),
        Y::Sequence(items) => items.into_iter().map(to_json).collect(),
        Y::Mapping(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| {
                    let key = match to_json(k) {
                        Value::String(s) => s,
                        other => other.to_string(),
                    };
                    (key, to_json(v))
                })
                .collect(),
        ),
        Y::Tagged(tagged) => to_json(tagged.value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn splits_lf_crlf_and_bom() {
        let s = split("---\na: 1\n---\nbody");
        assert_eq!(s.yaml, Some("a: 1\n"));
        assert_eq!(s.body_start, 13);

        let raw = "\u{feff}---\r\na: 1\r\n---\r\nbody";
        let s = split(raw);
        assert_eq!(s.yaml, Some("a: 1\r\n"));
        assert_eq!(&raw[s.body_start..], "body");
    }

    #[test]
    fn no_or_unclosed_block_is_body() {
        assert_eq!(split("# Title\n").yaml, None);
        assert_eq!(split("---\na: 1\n").yaml, None);
        assert_eq!(split("---").yaml, None);
        assert_eq!(split("----\na: 1\n---\n").yaml, None);
        let bom = split("\u{feff}# T");
        assert_eq!((bom.yaml, bom.body_start), (None, 3));
    }

    #[test]
    fn frontmatter_only_and_empty_block() {
        let s = split("---\na: 1\n---");
        assert_eq!((s.yaml, s.body_start), (Some("a: 1\n"), 12));
        assert_eq!(split("---\n---\n").yaml, Some(""));
        assert_eq!(parse(""), Ok(Map::new()));
    }

    #[test]
    fn values_become_json_and_dates_stay_strings() {
        let map = parse(
            "d: 2026-05-14\nt: 2026-05-14T10:00\ntags: [a, b]\nn: 3\nf: 0.5\nyes: true\n1: one\nx: !custom v\nnan: .nan\n",
        )
        .unwrap();
        assert_eq!(
            Value::Object(map),
            json!({"d": "2026-05-14", "t": "2026-05-14T10:00", "tags": ["a", "b"], "n": 3,
                   "f": 0.5, "yes": true, "1": "one", "x": "v", "nan": null})
        );
    }

    #[test]
    fn unclosed_block_is_flagged() {
        let s = split("---\ntitle: X\n\n# H\n");
        assert_eq!((s.yaml, s.body_start, s.unclosed), (None, 0, true));
        assert!(!split("# H\n").unclosed);
    }

    #[test]
    fn error_lines_are_file_lines_in_field_and_message() {
        let (line, message) = parse("a: 1\nb: [\n").unwrap_err();
        assert_eq!(line, 4);
        assert!(message.contains("at line 4 column 1"), "{message}");
        assert!(!message.contains("line 3"), "{message}");

        let (line, message) = parse("a: 1\n b: 2\n").unwrap_err();
        assert_eq!(line, 3);
        assert!(message.contains("at line 3 column 3"), "{message}");

        assert_eq!(parse("- a\n- b\n").unwrap_err().0, 2);
    }

    #[test]
    fn duplicate_keys_point_at_the_repeat() {
        let (line, message) = parse("a: 1\nb: 2\na: 3\n").unwrap_err();
        assert_eq!(line, 4);
        assert_eq!(message, "duplicate entry with key \"a\"");

        let (line, message) = parse("x:\n  k: 1\n  j: 2\n  'k': 3\n").unwrap_err();
        assert_eq!(line, 5);
        assert!(!message.contains("line"), "{message}");
    }
}
