//! Evaluation of core's `Filter` (plan 13 section 5).

use std::cmp::Ordering;

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use jiff::Timestamp;
use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use kbmcp_core::{Filter, Op};
use serde_json::{Map, Value};

use crate::Error;

/// A validated `Filter`, ready to test documents.
#[derive(Debug)]
pub(crate) struct Matcher {
    path: Option<GlobSet>,
    not_path: Option<GlobSet>,
    preds: Vec<Pred>,
    any: Vec<Matcher>,
}

#[derive(Debug)]
struct Pred {
    key: String,
    op: Op,
    value: Value,
}

impl Matcher {
    pub(crate) fn new(filter: &Filter) -> Result<Self, Error> {
        Ok(Self {
            path: globs(&filter.path)?,
            not_path: globs(&filter.not_path)?,
            preds: filter
                .where_
                .iter()
                .map(|w| {
                    check(w.op, &w.value).map_err(|message| Error::Value {
                        key: w.key.clone(),
                        op: w.op,
                        message,
                    })?;
                    Ok(Pred {
                        key: w.key.clone(),
                        op: w.op,
                        value: w.value.clone(),
                    })
                })
                .collect::<Result<_, Error>>()?,
            any: filter
                .any
                .iter()
                .map(Matcher::new)
                .collect::<Result<_, _>>()?,
        })
    }

    /// `path` is vault-relative with `/` separators.
    pub(crate) fn matches(&self, path: &str, frontmatter: &Map<String, Value>) -> bool {
        self.path.as_ref().is_none_or(|g| g.is_match(path))
            && !self.not_path.as_ref().is_some_and(|g| g.is_match(path))
            && self.preds.iter().all(|p| p.holds(frontmatter))
            && (self.any.is_empty() || self.any.iter().any(|f| f.matches(path, frontmatter)))
    }
}

fn globs(patterns: &[String]) -> Result<Option<GlobSet>, Error> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let mut set = GlobSetBuilder::new();
    for pattern in patterns {
        let glob = GlobBuilder::new(pattern)
            .literal_separator(true)
            .build()
            .map_err(|e| Error::Glob {
                glob: pattern.clone(),
                message: e.kind().to_string(),
            })?;
        set.add(glob);
    }
    set.build().map(Some).map_err(|e| Error::Glob {
        glob: patterns.join(", "),
        message: e.to_string(),
    })
}

/// The value shape each op takes.
fn check(op: Op, value: &Value) -> Result<(), &'static str> {
    let ok = match op {
        Op::Eq => is_scalar(value),
        Op::In | Op::Nin => value.as_array().is_some_and(|v| v.iter().all(is_scalar)),
        Op::Exists => value.is_boolean(),
        Op::Lt | Op::Lte | Op::Gt | Op::Gte => {
            value.is_number() || value.as_str().is_some_and(|s| when(s).is_some())
        }
    };
    ok.then_some(()).ok_or(match op {
        Op::Eq => "expected a string, number or bool",
        Op::In | Op::Nin => "expected an array of strings, numbers or bools",
        Op::Exists => "expected true or false",
        _ => "expected a number or an ISO-8601 date or datetime string",
    })
}

fn is_scalar(value: &Value) -> bool {
    value.is_string() || value.is_number() || value.is_boolean()
}

impl Pred {
    fn holds(&self, frontmatter: &Map<String, Value>) -> bool {
        let field = frontmatter.get(&self.key).filter(|v| !v.is_null());
        let some = |test: &dyn Fn(&Value) -> bool| match field {
            None => false,
            Some(Value::Array(items)) => items.iter().any(test),
            Some(v) => test(v),
        };
        let within = || {
            self.value
                .as_array()
                .is_some_and(|vs| some(&|x| vs.iter().any(|v| same(x, v))))
        };
        let ordered =
            |accept: fn(Ordering) -> bool| some(&|x| order(x, &self.value).is_some_and(accept));
        match self.op {
            Op::Eq => some(&|x| same(x, &self.value)),
            Op::In => within(),
            Op::Nin => !within(),
            Op::Exists => field.is_some() == (self.value == Value::Bool(true)),
            Op::Lt => ordered(Ordering::is_lt),
            Op::Lte => ordered(Ordering::is_le),
            Op::Gt => ordered(Ordering::is_gt),
            Op::Gte => ordered(Ordering::is_ge),
        }
    }
}

/// JSON equality with no coercion between types; numbers compare by value,
/// so `1` equals `1.0`.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(_), Value::Number(_)) => order(a, b) == Some(Ordering::Equal),
        _ => a == b,
    }
}

/// Numbers numerically, ISO-8601 date strings chronologically, anything
/// else not at all.
pub(crate) fn order(a: &Value, b: &Value) -> Option<Ordering> {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => match (x.as_i64(), y.as_i64()) {
            (Some(x), Some(y)) => Some(x.cmp(&y)),
            _ => x.as_f64()?.partial_cmp(&y.as_f64()?),
        },
        (Value::String(x), Value::String(y)) => Some(when(x)?.compare(when(y)?)),
        _ => None,
    }
}

/// A total order for sorting, unlike `order`: numbers, then date strings
/// (chronological), then other strings, then bools, then anything else.
pub(crate) fn sort_cmp(a: &Value, b: &Value) -> Ordering {
    let date = |v: &Value| v.as_str().and_then(when).map(When::civil);
    let rank = |v: &Value| match v {
        Value::Number(_) => 0,
        Value::String(s) if when(s).is_some() => 1,
        Value::String(_) => 2,
        Value::Bool(_) => 3,
        _ => 4,
    };
    rank(a).cmp(&rank(b)).then_with(|| match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let f = |n: &serde_json::Number| n.as_f64().unwrap_or(f64::NAN);
            f(x).total_cmp(&f(y))
        }
        _ => match (date(a), date(b)) {
            (Some(x), Some(y)) => x.cmp(&y),
            _ => a.to_string().cmp(&b.to_string()),
        },
    })
}

/// A point in time: an instant when the string has an offset, else a
/// civil datetime (a date alone is its midnight).
#[derive(Debug, Clone, Copy)]
enum When {
    Instant(Timestamp),
    Civil(DateTime),
}

impl When {
    /// Mixed comparisons read the civil side as UTC, so they do not depend
    /// on the machine's time zone.
    fn civil(self) -> DateTime {
        match self {
            When::Instant(t) => t.to_zoned_datetime(TimeZone::UTC).datetime(),
            When::Civil(dt) => dt,
        }
    }

    fn compare(self, other: When) -> Ordering {
        match (self, other) {
            (When::Instant(a), When::Instant(b)) => a.cmp(&b),
            _ => self.civil().cmp(&other.civil()),
        }
    }
}

fn when(s: &str) -> Option<When> {
    if let Ok(t) = s.parse::<Timestamp>() {
        return Some(When::Instant(t));
    }
    if let Ok(dt) = s.parse::<DateTime>() {
        return Some(When::Civil(dt));
    }
    s.parse::<Date>().ok().map(|d| When::Civil(d.into()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn filter(json: Value) -> Result<Matcher, Error> {
        Matcher::new(&serde_json::from_value(json).unwrap())
    }

    fn hits(f: Value, docs: &[(&str, Value)]) -> Vec<String> {
        let m = filter(f).unwrap();
        docs.iter()
            .filter(|(path, fm)| m.matches(path, fm.as_object().unwrap()))
            .map(|(path, _)| (*path).to_owned())
            .collect()
    }

    fn one(f: Value, fm: Value) -> bool {
        !hits(f, &[("a.md", fm)]).is_empty()
    }

    fn pred(key: &str, op: &str, value: Value) -> Value {
        json!({"where": [{"key": key, "op": op, "value": value}]})
    }

    #[test]
    fn globs_keep_star_within_a_segment() {
        let docs = [
            ("tickets/a/TICKET.md", json!({})),
            ("tickets/a/b/TICKET.md", json!({})),
            ("archive/tickets/a/TICKET.md", json!({})),
            ("notes/x1.md", json!({})),
            ("notes/X2.md", json!({})),
        ];
        assert_eq!(
            hits(json!({"path": ["tickets/*/TICKET.md"]}), &docs),
            ["tickets/a/TICKET.md"]
        );
        assert_eq!(
            hits(
                json!({"path": ["**/TICKET.md"], "not_path": ["archive/**"]}),
                &docs
            ),
            ["tickets/a/TICKET.md", "tickets/a/b/TICKET.md"]
        );
        assert_eq!(
            hits(
                json!({"path": ["notes/x[0-9].md", "{none,other}/*"]}),
                &docs
            ),
            ["notes/x1.md"]
        );
        assert_eq!(hits(json!({}), &docs).len(), 5);
    }

    #[test]
    fn eq_in_nin_on_scalars_and_lists() {
        let fm = json!({"state": "ready", "tags": ["nix", "ci"], "n": 3, "flag": true});
        assert!(one(pred("state", "eq", json!("ready")), fm.clone()));
        assert!(one(pred("tags", "eq", json!("ci")), fm.clone()));
        assert!(!one(pred("tags", "eq", json!("nixos")), fm.clone()));
        assert!(one(pred("flag", "eq", json!(true)), fm.clone()));
        assert!(one(pred("n", "eq", json!(3.0)), fm.clone()));
        assert!(!one(pred("n", "eq", json!("3")), fm.clone()));
        assert!(one(
            pred("state", "in", json!(["done", "ready"])),
            fm.clone()
        ));
        assert!(one(pred("tags", "in", json!(["x", "nix"])), fm.clone()));
        assert!(!one(pred("state", "nin", json!(["ready"])), fm.clone()));
        assert!(one(pred("state", "nin", json!(["done"])), fm.clone()));
        assert!(one(pred("missing", "nin", json!(["done"])), fm.clone()));
        assert!(!one(pred("missing", "in", json!(["done"])), fm.clone()));
        assert!(!one(pred("missing", "eq", json!("done")), fm.clone()));
        assert!(!one(pred("state", "in", json!([])), fm));
    }

    #[test]
    fn exists_treats_null_as_absent() {
        let fm = json!({"a": 1, "b": null});
        assert!(one(pred("a", "exists", json!(true)), fm.clone()));
        assert!(!one(pred("b", "exists", json!(true)), fm.clone()));
        assert!(one(pred("b", "exists", json!(false)), fm.clone()));
        assert!(one(pred("c", "exists", json!(false)), fm.clone()));
        assert!(!one(pred("a", "exists", json!(false)), fm));
    }

    #[test]
    fn ordering_on_dates_numbers_and_nothing_else() {
        let fm = json!({
            "due": "2026-03-01",
            "at": "2026-03-01T10:00:00",
            "utc": "2026-03-01T10:00:00Z",
            "n": 10,
            "f": 2.5,
            "s": "b",
            "dates": ["2025-01-01", "2027-01-01"],
        });
        let t = |key: &str, op: &str, v: Value| one(pred(key, op, v), fm.clone());
        assert!(t("due", "lt", json!("2026-03-02")));
        assert!(t("due", "gte", json!("2026-03-01")));
        assert!(!t("due", "gt", json!("2026-03-01")));
        assert!(t("at", "gt", json!("2026-03-01")));
        assert!(t("at", "lt", json!("2026-03-01T10:00:01")));
        assert!(t("utc", "lt", json!("2026-03-01T11:00:00+00:30")));
        assert!(t("utc", "gt", json!("2026-03-01")));
        assert!(t("n", "gt", json!(9)));
        assert!(t("n", "lte", json!(10.0)));
        assert!(t("f", "lt", json!(3)));
        assert!(!t("n", "lt", json!("2030-01-01")));
        assert!(!t("due", "lt", json!(99999999)));
        assert!(!t("s", "lt", json!("2030-01-01")));
        assert!(!t("missing", "lt", json!(1)));
        assert!(t("dates", "gt", json!("2026-12-31")));
        assert!(t("dates", "lt", json!("2025-06-01")));
        assert!(!t("dates", "gt", json!("2027-01-01")));
    }

    #[test]
    fn any_ors_sub_filters_and_parts_and_together() {
        let docs = [
            ("p/a.md", json!({"status": "active"})),
            ("p/b.md", json!({"status": "paused", "pinned": true})),
            ("p/c.md", json!({"status": "done"})),
            ("q/d.md", json!({"status": "active"})),
        ];
        let f = json!({
            "path": ["p/*"],
            "any": [
                {"where": [{"key": "status", "op": "eq", "value": "active"}]},
                {"where": [{"key": "pinned", "op": "exists", "value": true}]}
            ]
        });
        assert_eq!(hits(f, &docs), ["p/a.md", "p/b.md"]);
    }

    #[test]
    fn invalid_globs_and_value_types_are_errors() {
        assert!(matches!(
            filter(json!({"path": ["a/[b"]})),
            Err(Error::Glob { .. })
        ));
        assert!(matches!(
            filter(json!({"any": [{"not_path": ["{a"]}]})),
            Err(Error::Glob { .. })
        ));
        let bad = [
            ("eq", json!(["a"])),
            ("eq", json!(null)),
            ("eq", json!({"a": 1})),
            ("in", json!("a")),
            ("nin", json!([["a"]])),
            ("exists", json!("yes")),
            ("lt", json!(true)),
            ("gte", json!("soon")),
            ("lt", json!(["2026-01-01"])),
        ];
        for (op, value) in bad {
            let err = filter(pred("k", op, value.clone())).unwrap_err();
            assert!(matches!(err, Error::Value { .. }), "{op} {value}: {err}");
        }
        let msg = filter(pred("due", "lt", json!("soon")))
            .unwrap_err()
            .to_string();
        assert!(msg.contains("`due`") && msg.contains("lt"), "{msg}");
    }
}
