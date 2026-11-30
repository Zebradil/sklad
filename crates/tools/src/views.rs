use std::collections::BTreeMap;

use kbmcp_core::Document;
use kbmcp_framework::FieldType;
use kbmcp_storage::kb::Snapshot;
use schemars::JsonSchema;
use serde::Serialize;

#[derive(Debug, Serialize, JsonSchema)]
pub struct Page<T> {
    pub items: Vec<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct EntitySummary {
    pub path: String,
    pub kind: String,
    pub slug: String,
    /// The value of the kind's state field, when it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// The kind's date and datetime fields that are set.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub dates: BTreeMap<String, String>,
    pub tags: Vec<String>,
    pub mtime: String,
    pub blob_sha: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct SearchHit {
    pub path: String,
    pub kind: String,
    pub slug: String,
    pub title: String,
    /// Heading trail of the matching section, below the title.
    pub heading: Vec<String>,
    /// First and last line of the section, 1-based, inclusive.
    pub lines: (usize, usize),
    pub snippet: String,
    pub score: f64,
    pub blob_sha: String,
}

pub fn mtime_to_iso(unix_secs: i64) -> String {
    jiff::Timestamp::from_second(unix_secs)
        .map(|t| t.to_string())
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned())
}

/// A top-level frontmatter value as text, for scalar values.
pub fn fm_str(d: &Document, key: &str) -> Option<String> {
    match d.frontmatter.get(key)? {
        serde_json::Value::String(s) => Some(s.clone()),
        v @ (serde_json::Value::Number(_) | serde_json::Value::Bool(_)) => Some(v.to_string()),
        _ => None,
    }
}

/// The `tags` frontmatter list.
pub fn tags(d: &Document) -> Vec<String> {
    match d.frontmatter.get("tags") {
        Some(serde_json::Value::Array(a)) => a
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        Some(serde_json::Value::String(s)) => vec![s.clone()],
        _ => Vec::new(),
    }
}

pub fn entity_summary(s: &Snapshot, d: &Document) -> EntitySummary {
    let (kind, slug) = crate::kb::kind_slug(s, &d.path);
    let def = s.framework.kind(&kind);
    let state = def
        .and_then(|k| k.state.as_ref())
        .and_then(|st| fm_str(d, &st.field));
    let dates = def
        .map(|k| k.fields.as_slice())
        .unwrap_or_default()
        .iter()
        .filter(|f| {
            matches!(
                f.ty,
                FieldType::Date | FieldType::Datetime | FieldType::PartialDate
            )
        })
        .filter_map(|f| Some((f.name.clone(), fm_str(d, &f.name)?)))
        .collect();
    EntitySummary {
        path: d.path.clone(),
        kind,
        slug,
        state,
        dates,
        tags: tags(d),
        mtime: mtime_to_iso(s.mtime(&d.path)),
        blob_sha: d.blob_sha.clone(),
    }
}
