//! The filter flags of plan 13 §5, lowered to a core `Filter`.

use std::fmt;

use kbmcp_core::{Filter, Op, Where};
use serde_json::Value;

/// A bad argument: exit code 2 (plan 13 §11).
#[derive(Debug)]
pub struct BadArgs(pub String);

impl fmt::Display for BadArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BadArgs {}

/// Parses `KEY OP VALUE`; spaces around a symbolic operator are optional
/// (`tags=home`).
pub fn parse_where(input: &str) -> Result<Where, String> {
    let input = input.trim();
    let key_end = input
        .find(|c: char| c.is_whitespace() || matches!(c, '=' | '!' | '<' | '>'))
        .unwrap_or(input.len());
    let (key, rest) = input.split_at(key_end);
    if key.is_empty() {
        return Err(format!("`{input}`: expected KEY OP VALUE"));
    }
    let rest = rest.trim_start();
    let op_end = match ["!=", "<=", ">=", "=", "<", ">"]
        .iter()
        .find(|s| rest.starts_with(*s))
    {
        Some(symbol) => symbol.len(),
        None => rest.find(char::is_whitespace).unwrap_or(rest.len()),
    };
    let (op, value) = rest.split_at(op_end);
    let value = value.trim();
    let (op, value) = match op {
        "eq" | "=" => (Op::Eq, scalar(value)?),
        "!=" => (Op::Nin, Value::Array(vec![scalar(value)?])),
        "in" => (Op::In, list(value)?),
        "nin" => (Op::Nin, list(value)?),
        "lt" | "<" => (Op::Lt, scalar(value)?),
        "lte" | "<=" => (Op::Lte, scalar(value)?),
        "gt" | ">" => (Op::Gt, scalar(value)?),
        "gte" | ">=" => (Op::Gte, scalar(value)?),
        "exists" | "missing" if value.is_empty() => (Op::Exists, Value::Bool(op == "exists")),
        "exists" | "missing" => return Err(format!("`{op}` takes no value")),
        "" => return Err(format!("`{input}`: expected KEY OP VALUE")),
        _ => return Err(format!("unknown operator `{op}`")),
    };
    Ok(Where {
        key: key.to_owned(),
        op,
        value,
    })
}

/// A YAML scalar, so `3` is a number and `true` a bool; quotes force a
/// string.
fn scalar(input: &str) -> Result<Value, String> {
    if input.is_empty() {
        return Err("missing value".to_owned());
    }
    let value = serde_norway::from_str::<Value>(input).map_err(|e| format!("`{input}`: {e}"))?;
    checked(input, value)
}

fn checked(input: &str, value: Value) -> Result<Value, String> {
    match value {
        v @ (Value::String(_) | Value::Number(_) | Value::Bool(_)) => Ok(v),
        Value::Null if matches!(input, "null" | "Null" | "NULL" | "~") => {
            Err(format!("`{input}` is null; use `exists` or `missing`"))
        }
        // `#x` is a YAML comment, `.inf` and `.nan` have no JSON form.
        Value::Null => Err(format!(
            "`{input}` is a YAML comment or a non-finite number; quote it to compare a string"
        )),
        _ => Err(format!("`{input}` is not a scalar")),
    }
}

/// Comma-separated scalars, read as a YAML flow sequence so a quoted value
/// may hold a comma.
fn list(input: &str) -> Result<Value, String> {
    if input.is_empty() {
        return Err("missing value".to_owned());
    }
    let values: Vec<Value> =
        serde_norway::from_str(&format!("[{input}]")).map_err(|e| format!("`{input}`: {e}"))?;
    values
        .into_iter()
        .map(|v| checked(input, v))
        .collect::<Result<_, _>>()
        .map(Value::Array)
}

/// `base` AND `extra`. `extra` must have no `any`: the flags and kind
/// filters this joins never do.
pub fn and(mut base: Filter, extra: Filter) -> Filter {
    debug_assert!(extra.any.is_empty());
    base.not_path.extend(extra.not_path);
    base.where_.extend(extra.where_);
    if !extra.path.is_empty() {
        // `path` globs OR together, so another filter's globs nest below `any`.
        let any = std::mem::take(&mut base.any);
        base.any = vec![Filter {
            path: extra.path,
            any,
            ..Filter::default()
        }];
    }
    base
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn w(input: &str) -> (String, Op, Value) {
        let w = parse_where(input).unwrap();
        (w.key, w.op, w.value)
    }

    #[test]
    fn parses_where_forms() {
        assert_eq!(
            w("state in ready,in-progress"),
            ("state".into(), Op::In, json!(["ready", "in-progress"]))
        );
        assert_eq!(w("tags=home"), ("tags".into(), Op::Eq, json!("home")));
        assert_eq!(w("n >= 3"), ("n".into(), Op::Gte, json!(3)));
        assert_eq!(w("n eq '3'"), ("n".into(), Op::Eq, json!("3")));
        assert_eq!(w("x != true"), ("x".into(), Op::Nin, json!([true])));
        assert_eq!(w("due exists"), ("due".into(), Op::Exists, json!(true)));
        assert_eq!(w("due missing"), ("due".into(), Op::Exists, json!(false)));
        assert_eq!(
            w("state in 'a,b', c"),
            ("state".into(), Op::In, json!(["a,b", "c"]))
        );
        assert!(
            parse_where("tags eq #home")
                .unwrap_err()
                .contains("quote it")
        );
        assert!(parse_where("x = .inf").unwrap_err().contains("quote it"));
        assert_eq!(
            w("due < 2026-11-01"),
            ("due".into(), Op::Lt, json!("2026-11-01"))
        );
        for bad in [
            "",
            "=x",
            "a",
            "a like b",
            "a =",
            "a exists 1",
            "a = [1]",
            "a = ~",
        ] {
            assert!(parse_where(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn and_keeps_both_path_sets() {
        let json_filter: Filter = serde_json::from_str(
            r#"{"path":["a/**"],"any":[{"path":["a/x.md"]},{"path":["a/y.md"]}]}"#,
        )
        .unwrap();
        let kind = Filter {
            path: vec!["a/*.md".into()],
            not_path: vec!["archive/**".into()],
            ..Filter::default()
        };
        let f = and(json_filter, kind);
        assert_eq!(f.path, ["a/**"]);
        assert_eq!(f.not_path, ["archive/**"]);
        assert_eq!(f.any.len(), 1);
        assert_eq!(f.any[0].path, ["a/*.md"]);
        assert_eq!(f.any[0].any.len(), 2);
    }
}
