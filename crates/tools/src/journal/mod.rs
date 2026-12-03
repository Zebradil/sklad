pub mod append;

use rmcp::ErrorData;
use sklad_framework::{NewFile, NewOptions};
use sklad_storage::kb::Snapshot;

use crate::error;

/// The `kind` unit for `date` (`YYYY-MM-DD`, already validated): its path
/// and, when it does not exist yet, the content it starts with.
pub(crate) fn entry(s: &Snapshot, kind: &str, date: &str) -> Result<NewFile, ErrorData> {
    let day: jiff::civil::Date = date
        .parse()
        .map_err(|_| error::invalid_args("date", "must be YYYY-MM-DD"))?;
    let now = day
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .map_err(error::internal)?;
    let opts = NewOptions {
        now,
        bind: Default::default(),
        set: Vec::new(),
        path: None,
    };
    crate::write::new_unit(s, kind, date, &opts)
}

/// Today's date in `tz_name`, UTC when the zone does not resolve.
pub fn today_in_tz(tz_name: &str) -> String {
    crate::write::now_in(tz_name)
        .strftime("%Y-%m-%d")
        .to_string()
}
