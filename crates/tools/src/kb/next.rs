//! `kb_next` — `sklad next` over the server's snapshot: active work items,
//! then open tasks in date buckets (plan 12 §3).

use rmcp::ErrorData;
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::Deserialize;
use sklad_framework::NextOptions;
use sklad_storage::kb::Kb;

use crate::error;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// Also inactive work items and the stale and later task buckets.
    #[serde(default)]
    pub all: bool,
    /// Days ahead that count as upcoming (default 7).
    #[serde(default)]
    pub horizon: Option<u32>,
    /// YYYY-MM-DD. Default: today in the server's time zone.
    #[serde(default)]
    pub today: Option<String>,
    /// At most this many tasks.
    #[serde(default)]
    pub limit: Option<u32>,
    /// Only this file or directory, e.g. one project or one ticket.
    #[serde(default, rename = "in")]
    pub within: Option<String>,
}

pub async fn run(kb: &Kb, tz: &str, args: Args) -> Result<CallToolResult, ErrorData> {
    let today = match args.today.as_deref().map(str::trim) {
        Some(d) => d
            .parse()
            .map_err(|_| error::invalid_args("today", "must be YYYY-MM-DD"))?,
        None => crate::write::now_in(tz).date(),
    };
    let defaults = NextOptions::default();
    let opts = NextOptions {
        all: args.all,
        horizon: args.horizon.map_or(defaults.horizon, i64::from),
        limit: args.limit.map(|l| l as usize),
        within: args
            .within
            .map(|w| w.trim().trim_matches('/').to_owned())
            .filter(|w| !w.is_empty()),
        ..defaults
    };
    let s = kb.snapshot();
    let next = s.framework.next(s.docs(), today, &opts);
    let value = serde_json::to_value(&next).map_err(error::internal)?;
    Ok(CallToolResult::structured(value))
}
