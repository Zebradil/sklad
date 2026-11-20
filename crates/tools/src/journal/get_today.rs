use std::sync::Arc;

use kbmcp_storage::index::Index;
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::date::validate_iso_date;
use crate::error;
use crate::kb::get::row_to_view;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Optional ISO date (YYYY-MM-DD). Defaults to "today" in the configured
    /// `journal_tz` zone (falls back to UTC if that zone fails to resolve).
    #[serde(default)]
    pub date: Option<String>,
}

pub async fn run(
    index: &Arc<Index>,
    tz_name: &str,
    args: Args,
) -> Result<CallToolResult, ErrorData> {
    let date = match args.date {
        Some(s) => {
            validate_iso_date(&s).map_err(|m| error::invalid_args("date", m))?;
            s
        }
        None => today_in_tz(tz_name),
    };

    let path = journal_path_for(&date);
    let row = index.get_entity(&path).await.map_err(error::internal)?;

    match row {
        None => Ok(CallToolResult::structured(serde_json::Value::Null)),
        Some(row) => {
            let view = row_to_view(&row)?;
            let value = serde_json::to_value(&view).map_err(error::internal)?;
            Ok(CallToolResult::structured(value))
        }
    }
}

pub fn today_in_tz(tz_name: &str) -> String {
    let now = jiff::ZonedDateTime::now();
    let zoned = now
        .clone()
        .in_tz(tz_name)
        .unwrap_or_else(|_| now.with_time_zone(jiff::tz::TimeZone::UTC));
    zoned.strftime("%Y-%m-%d").to_string()
}

pub fn journal_path_for(date_iso: &str) -> String {
    // date_iso is already validated as YYYY-MM-DD when this is called.
    let year = &date_iso[..4];
    let month = &date_iso[5..7];
    format!("journal/{year}/{month}/{date_iso}.md")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_for_known_date() {
        assert_eq!(
            journal_path_for("2026-05-14"),
            "journal/2026/05/2026-05-14.md"
        );
    }
}
