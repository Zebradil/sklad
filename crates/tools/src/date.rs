/// Validate a `YYYY-MM-DD` ISO date string. Returns a static error message
/// suitable for surfacing through `error::invalid_args`.
pub fn validate_iso_date(s: &str) -> Result<(), &'static str> {
    jiff::civil::Date::strptime("%Y-%m-%d", s)
        .map(|_| ())
        .map_err(|_| "must be ISO date YYYY-MM-DD")
}

/// Parse a `YYYY-MM-DD` string into a Unix timestamp (seconds) at the start of
/// that day in UTC. Used by `kb_list`'s and `inbox_list`'s `since` filter.
pub fn parse_since_date(s: &str) -> Result<i64, &'static str> {
    let date =
        jiff::civil::Date::strptime("%Y-%m-%d", s).map_err(|_| "must be ISO date YYYY-MM-DD")?;
    let ts = date
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .map_err(|_| "invalid date for UTC")?
        .timestamp();
    Ok(ts.as_second())
}
