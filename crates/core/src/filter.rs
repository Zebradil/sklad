//! The generic document filter shared by framework and retrieval (plan 13,
//! section 5). The framework compiles a kind into a `Filter`; retrieval
//! evaluates it. This module holds the data shape only.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A document matches when every present part matches.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    /// Vault-relative globs, ORed. Empty means every document.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<String>,
    /// Vault-relative globs, ORed. A match excludes the document.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_path: Vec<String>,
    /// Frontmatter predicates, ANDed.
    #[serde(default, rename = "where", skip_serializing_if = "Vec::is_empty")]
    pub where_: Vec<Where>,
    /// Sub-filters, ORed. Empty means no constraint.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub any: Vec<Filter>,
}

/// One predicate on a top-level frontmatter key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Where {
    pub key: String,
    pub op: Op,
    pub value: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Op {
    Eq,
    In,
    Nin,
    Exists,
    Lt,
    Lte,
    Gt,
    Gte,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_the_plan_13_example() {
        let json = r#"{"path":["tickets/*/TICKET.md"],"not_path":["archive/**"],"where":[{"key":"state","op":"in","value":["ready","in-progress"]}]}"#;
        let f: Filter = serde_json::from_str(json).unwrap();
        assert_eq!(f.where_[0].op, Op::In);
        assert!(f.any.is_empty());
        assert_eq!(serde_json::to_string(&f).unwrap(), json);
    }

    #[test]
    fn rejects_unknown_op_and_fields() {
        assert!(
            serde_json::from_str::<Filter>(r#"{"where":[{"key":"a","op":"regex","value":"x"}]}"#)
                .is_err()
        );
        assert!(serde_json::from_str::<Filter>(r#"{"paths":["x"]}"#).is_err());
    }
}
