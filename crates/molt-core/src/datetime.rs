//! UTC dates and times in their one canonical spelling: parse, format,
//! compare, so one value has one byte form on every node.

use chrono::{Datelike, NaiveDate, NaiveDateTime};

const DATE_FMT: &str = "%Y-%m-%d";
const DATETIME_FMT: &str = "%Y-%m-%dT%H:%M";
/// Four-digit years only: chrono's `%Y` round-trips signed years too.
pub(crate) const YEARS: std::ops::RangeInclusive<i32> = 0..=9999;

/// A `YYYY-MM-DD` date in its canonical spelling, or `None` (`2026-8-1`
/// does not round-trip and is refused).
#[must_use]
pub fn parse_date(s: &str) -> Option<NaiveDate> {
    let d = NaiveDate::parse_from_str(s, DATE_FMT).ok()?;
    (YEARS.contains(&d.year()) && fmt_date(d) == s).then_some(d)
}

/// A `YYYY-MM-DDTHH:MM` time in its canonical spelling, or `None`.
#[must_use]
pub fn parse_datetime(s: &str) -> Option<NaiveDateTime> {
    let t = NaiveDateTime::parse_from_str(s, DATETIME_FMT).ok()?;
    (YEARS.contains(&t.year()) && fmt_datetime(t) == s).then_some(t)
}

/// The canonical spelling of a date.
#[must_use]
pub fn fmt_date(d: NaiveDate) -> String {
    d.format(DATE_FMT).to_string()
}

/// The canonical spelling of a time.
#[must_use]
pub fn fmt_datetime(t: NaiveDateTime) -> String {
    t.format(DATETIME_FMT).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_years_are_refused() {
        assert!(parse_date("0000-01-01").is_some());
        assert!(parse_date("9999-12-31").is_some());
        assert!(parse_date("+10000-01-01").is_none());
        assert!(parse_date("-0001-12-31").is_none());
        assert!(parse_date("-262143-01-01").is_none());
        assert!(parse_datetime("+10000-01-01T00:00").is_none());
        assert!(parse_datetime("-0001-01-01T00:00").is_none());
    }

    #[test]
    fn dates_round_trip_or_are_refused() {
        assert!(parse_date("2026-08-01").is_some());
        assert!(parse_date("2026-8-1").is_none());
        assert!(parse_date("2026-02-30").is_none());
        assert!(parse_date("2026-08-01 ").is_none());
        assert!(parse_datetime("2026-11-03T09:00").is_some());
        assert!(parse_datetime("2026-11-03T9:00").is_none());
        assert!(parse_datetime("2026-11-03T09:00:00").is_none());
        assert!(parse_datetime("2026-11-03 09:00").is_none());
    }
}
