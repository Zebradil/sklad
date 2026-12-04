//! Frontmatter field types (plan 12 §1.4, mechanism M4).

use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FieldType {
    Text,
    Date,
    PartialDate,
    Datetime,
    Enum,
    Tags,
    Ref,
}

impl FieldType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Date => "date",
            Self::PartialDate => "partial-date",
            Self::Datetime => "datetime",
            Self::Enum => "enum",
            Self::Tags => "tags",
            Self::Ref => "ref",
        }
    }
}

#[derive(Debug, Clone)]
pub struct FieldDef {
    pub name: String,
    pub ty: FieldType,
    pub required: bool,
    /// `enum` values, in definition order.
    pub values: Vec<String>,
    /// `text` pattern, as written (anchored when applied).
    pub pattern: Option<String>,
    /// `ref` target kind.
    pub kind: Option<String>,
    /// A path-pattern string `sklad new` fills from its bindings.
    pub default: Option<String>,
    pub(crate) regex: Option<Regex>,
    pub(crate) default_pattern: Option<crate::pattern::Pattern>,
}

/// An empty YAML value (`issue:`) or blank string counts as absent.
pub(crate) fn is_empty(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        _ => false,
    }
}

impl FieldDef {
    /// Checks a present, non-empty value against the type. `ref` targets
    /// are checked by the caller, which knows the units.
    pub(crate) fn validate(&self, value: &Value) -> Result<(), String> {
        let text = match value {
            Value::String(s) => Some(s.as_str()),
            _ => None,
        };
        let ok = match self.ty {
            FieldType::Text => match value {
                Value::String(s) => self.regex.as_ref().is_none_or(|re| re.is_match(s)),
                Value::Number(_) | Value::Bool(_) => self
                    .regex
                    .as_ref()
                    .is_none_or(|re| re.is_match(&value.to_string())),
                _ => false,
            },
            FieldType::Date => text.is_some_and(is_date),
            FieldType::PartialDate => text.is_some_and(is_partial_date),
            FieldType::Datetime => text.is_some_and(is_datetime),
            FieldType::Enum => text.is_some_and(|s| self.values.iter().any(|v| v == s)),
            FieldType::Tags => match value {
                Value::Array(items) => items
                    .iter()
                    .all(|t| t.as_str().is_some_and(|s| TAG.is_match(s))),
                _ => false,
            },
            FieldType::Ref => text.is_some(),
        };
        if ok {
            return Ok(());
        }
        let expected = match (self.ty, &self.pattern) {
            (FieldType::Text, Some(p)) => format!("text matching `{p}`"),
            (FieldType::Enum, _) => format!("one of {}", self.values.join(", ")),
            (FieldType::Date, _) => "a date YYYY-MM-DD".to_owned(),
            (FieldType::PartialDate, _) => "a date YYYY-MM-DD or MM-DD".to_owned(),
            (FieldType::Datetime, _) => "a datetime YYYY-MM-DDTHH:mm[:ss][offset]".to_owned(),
            (FieldType::Tags, _) => "a list of tags".to_owned(),
            (ty, _) => ty.as_str().to_owned(),
        };
        // The value itself stays out: it may be a secret.
        Err(format!("`{}` must be {expected}", self.name))
    }
}

static TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][\w/-]*$").expect("static pattern compiles"));

static DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([0-9]{4})-([0-9]{2})-([0-9]{2})$").expect("static pattern compiles")
});

static PARTIAL_DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:([0-9]{4})-)?([0-9]{2})-([0-9]{2})$").expect("static pattern compiles")
});

static DATETIME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^([0-9]{4})-([0-9]{2})-([0-9]{2})T([0-9]{2}):([0-9]{2})(?::([0-9]{2})(?:\.[0-9]+)?)?(?:Z|[+-][0-9]{2}:[0-9]{2})?$",
    )
    .expect("static pattern compiles")
});

pub(crate) fn is_date(s: &str) -> bool {
    DATE.captures(s)
        .is_some_and(|c| crate::pattern::is_date(&c[1], &c[2], &c[3]))
}

/// A year-less date is checked against a leap year, so `02-29` passes.
fn is_partial_date(s: &str) -> bool {
    PARTIAL_DATE.captures(s).is_some_and(|c| {
        let year = c.get(1).map_or("2000", |m| m.as_str());
        crate::pattern::is_date(year, &c[2], &c[3])
    })
}

fn is_datetime(s: &str) -> bool {
    DATETIME.captures(s).is_some_and(|c| {
        let num = |i: usize| c.get(i).map_or(Ok(0), |m| m.as_str().parse::<u8>());
        crate::pattern::is_date(&c[1], &c[2], &c[3])
            && matches!((num(4), num(5), num(6)), (Ok(h), Ok(m), Ok(s)) if h < 24 && m < 60 && s < 60)
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn field(ty: FieldType) -> FieldDef {
        FieldDef {
            name: "f".to_owned(),
            ty,
            required: false,
            values: vec!["a".to_owned(), "b".to_owned()],
            pattern: None,
            kind: None,
            default: None,
            regex: None,
            default_pattern: None,
        }
    }

    fn ok(ty: FieldType, v: Value) -> bool {
        field(ty).validate(&v).is_ok()
    }

    #[test]
    fn types() {
        assert!(ok(FieldType::Date, json!("2026-02-28")));
        assert!(!ok(FieldType::Date, json!("2026-02-30")));
        assert!(!ok(FieldType::Date, json!("2026-2-3")));
        assert!(ok(FieldType::PartialDate, json!("02-29")));
        assert!(ok(FieldType::PartialDate, json!("1990-12-01")));
        assert!(!ok(FieldType::PartialDate, json!("13-01")));
        assert!(ok(FieldType::Datetime, json!("2026-05-14T10:00")));
        assert!(ok(
            FieldType::Datetime,
            json!("2026-05-14T10:00:59.123456789+02:00")
        ));
        assert!(ok(FieldType::Datetime, json!("2026-05-14T10:00:00Z")));
        assert!(!ok(FieldType::Datetime, json!("2026-05-14T24:00")));
        assert!(!ok(FieldType::Datetime, json!("2026-05-14")));
        assert!(ok(FieldType::Enum, json!("a")));
        assert!(!ok(FieldType::Enum, json!("c")));
        assert!(ok(FieldType::Tags, json!(["x", "team-a/b_c"])));
        assert!(!ok(FieldType::Tags, json!("x")));
        assert!(!ok(FieldType::Tags, json!(["-x"])));
        assert!(ok(FieldType::Text, json!("anything")));
        assert!(!ok(FieldType::Text, json!(["list"])));
        assert!(ok(FieldType::Ref, json!("some-id")));
        assert!(!ok(FieldType::Ref, json!(3)));
    }

    #[test]
    fn text_pattern_is_anchored() {
        let mut f = field(FieldType::Text);
        f.pattern = Some(r"org/repo#\d+".to_owned());
        f.regex = Some(Regex::new(r"^(?:org/repo#\d+)$").unwrap());
        assert!(f.validate(&json!("org/repo#12")).is_ok());
        let err = f.validate(&json!("x org/repo#12")).unwrap_err();
        assert!(err.contains("matching"), "{err}");
    }

    #[test]
    fn empty_values_are_absent() {
        assert!(is_empty(None));
        assert!(is_empty(Some(&Value::Null)));
        assert!(is_empty(Some(&json!("  "))));
        assert!(!is_empty(Some(&json!([]))));
    }
}
