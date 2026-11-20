use std::sync::Arc;

use kbmcp_storage::index::{DueRange, Index};
use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::date::validate_iso_date;
use crate::error;
use crate::views::{Page, task_view};

const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 200;
const DEFAULT_UPCOMING_DAYS: i32 = 7;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, tag = "kind", rename_all = "snake_case")]
pub enum Scope {
    Today,
    Overdue,
    Upcoming {
        #[serde(default)]
        days: Option<i32>,
    },
    Range {
        from: String,
        to: String,
    },
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    pub scope: Scope,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub include_done: Option<bool>,
}

pub async fn run(index: &Arc<Index>, args: Args) -> Result<CallToolResult, ErrorData> {
    if args.cursor.is_some() {
        return Err(error::invalid_args(
            "cursor",
            "pagination by cursor is not yet implemented for tasks_list_due",
        ));
    }

    let limit = args.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as i64;
    let include_done = args.include_done.unwrap_or(false);

    let today = today_utc_iso();
    let range = match args.scope {
        Scope::Today => DueRange::Today(today),
        Scope::Overdue => DueRange::Overdue(today),
        Scope::Upcoming { days } => {
            let n = days.unwrap_or(DEFAULT_UPCOMING_DAYS);
            if !(1..=365).contains(&n) {
                return Err(error::invalid_args(
                    "scope.days",
                    "must be between 1 and 365",
                ));
            }
            DueRange::Upcoming(today, n)
        }
        Scope::Range { from, to } => {
            validate_iso_date(&from).map_err(|m| error::invalid_args("scope.from", m))?;
            validate_iso_date(&to).map_err(|m| error::invalid_args("scope.to", m))?;
            if from > to {
                return Err(error::invalid_args("scope.from", "must be <= scope.to"));
            }
            DueRange::Range(from, to)
        }
    };

    let rows = index
        .tasks_due(&range, limit, include_done)
        .await
        .map_err(error::internal)?;

    let page = Page {
        items: rows.iter().map(task_view).collect(),
        next_cursor: None,
    };
    let value = serde_json::to_value(&page).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}

fn today_utc_iso() -> String {
    jiff::ZonedDateTime::now()
        .with_time_zone(jiff::tz::TimeZone::UTC)
        .strftime("%Y-%m-%d")
        .to_string()
}
