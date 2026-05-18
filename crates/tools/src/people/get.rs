use std::sync::Arc;

use kbmcp_storage::index::Index;
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::error;
use crate::kb::get::row_to_view;

const TRIGRAM_THRESHOLD: f64 = 0.55;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Exact slug under `people/`. Mutually exclusive with `name`.
    #[serde(default)]
    pub slug: Option<String>,
    /// Free-text name; matched fuzzily against `people/` slugs by trigram
    /// score. Returns null if no slug meets the threshold (0.55).
    #[serde(default)]
    pub name: Option<String>,
}

pub async fn run(index: &Arc<Index>, args: Args) -> Result<CallToolResult, ErrorData> {
    let slug = args
        .slug
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let name = args
        .name
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    match (slug.as_deref(), name.as_deref()) {
        (None, None) => {
            return Err(error::invalid_args(
                "slug|name",
                "exactly one of `slug` or `name` must be provided",
            ));
        }
        (Some(_), Some(_)) => {
            return Err(error::invalid_args(
                "slug|name",
                "exactly one of `slug` or `name` must be provided, not both",
            ));
        }
        _ => {}
    }

    let target_slug: Option<String> = if let Some(s) = slug {
        Some(s)
    } else {
        let name = name.unwrap();
        let mut slugs: Vec<String> = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let listed = index
                .list_entities(
                    Some("person"),
                    &kbmcp_storage::index::ListFilters::default(),
                    cursor.as_deref(),
                    1_000,
                )
                .await
                .map_err(error::internal)?;
            slugs.extend(listed.items.iter().map(|e| e.slug.clone()));
            match listed.next_cursor {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        best_match(&name, &slugs)
    };

    let Some(slug) = target_slug else {
        return Ok(CallToolResult::structured(serde_json::Value::Null));
    };

    let row = index
        .get_entity_by_kind_slug("person", &slug)
        .await
        .map_err(error::internal)?;

    match row {
        None => Ok(CallToolResult::structured(serde_json::Value::Null)),
        Some(row) => {
            let view = row_to_view(&row)?;
            let value = serde_json::to_value(&view).map_err(error::internal)?;
            Ok(CallToolResult::structured(value))
        }
    }
}

/// Pick the best-scoring slug whose trigram-Dice similarity meets the
/// threshold. Ties are broken alphabetically.
pub fn best_match(name: &str, slugs: &[String]) -> Option<String> {
    let needle = normalize(name);
    let mut scored: Vec<(f64, &String)> = slugs
        .iter()
        .map(|s| (trigram_dice(&needle, &normalize(s)), s))
        .filter(|(score, _)| *score >= TRIGRAM_THRESHOLD)
        .collect();
    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.cmp(b.1))
    });
    scored.first().map(|(_, s)| (*s).clone())
}

fn normalize(s: &str) -> String {
    s.to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect()
}

fn trigrams(s: &str) -> std::collections::HashSet<String> {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() < 3 {
        return std::collections::HashSet::new();
    }
    let mut out = std::collections::HashSet::new();
    for window in chars.windows(3) {
        out.insert(window.iter().collect::<String>());
    }
    out
}

fn trigram_dice(a: &str, b: &str) -> f64 {
    let ta = trigrams(a);
    let tb = trigrams(b);
    if ta.is_empty() || tb.is_empty() {
        return 0.0;
    }
    let intersection = ta.intersection(&tb).count() as f64;
    (2.0 * intersection) / (ta.len() + tb.len()) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_match_scores_one() {
        let s = vec!["jane-doe".to_owned(), "john-smith".to_owned()];
        assert_eq!(best_match("jane-doe", &s).as_deref(), Some("jane-doe"));
    }

    #[test]
    fn typo_match_within_threshold() {
        let s = vec!["alex-merrick".to_owned()];
        assert_eq!(
            best_match("alex merrick", &s).as_deref(),
            Some("alex-merrick")
        );
    }

    #[test]
    fn no_match_returns_none() {
        let s = vec!["alex-merrick".to_owned()];
        assert_eq!(best_match("zzz-totally-unrelated", &s), None);
    }
}
