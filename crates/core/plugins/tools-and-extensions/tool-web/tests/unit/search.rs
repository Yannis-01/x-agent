//! The month-and-year stamp placed in the WebSearch description.

use crate::search::{month_year, search_description};

#[test]
fn month_year_follows_the_gregorian_calendar() {
    // 2026-12-01T00:00:00Z, 2024-02-29T12:00:00Z and 2000-01-01T00:00:00Z.
    assert_eq!(month_year(1_796_083_200).as_deref(), Some("December 2026"));
    assert_eq!(month_year(1_709_208_000).as_deref(), Some("February 2024"));
    assert_eq!(month_year(946_684_800).as_deref(), Some("January 2000"));
}

#[test]
fn month_year_handles_dates_before_the_epoch() {
    // 1969-12-31T23:59:59Z is one second before the epoch.
    assert_eq!(month_year(-1).as_deref(), Some("December 1969"));
}

#[test]
fn description_carries_the_month_and_the_sources_requirement() {
    let description = search_description("December 2026");
    assert!(description.contains("The current month is December 2026."));
    assert!(description.contains("\"Sources:\" section must be appended"));
}
