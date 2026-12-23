//! 时间线查询的单元测试：窗口解析、过滤与截断。期望值来自 old_perf.md §3.4。

use crate::timeline::{parse_window, query_timeline};
use core_wire::responses::perf::{
    PerfEvent, PerfEventSpan, PerfEventSpanType,
};

fn span(module: &str, name: &str, duration_ms: f64, ts_ms: f64) -> PerfEvent {
    PerfEvent::Span(PerfEventSpan {
        ts: ts_ms,
        session_id: None,
        pid: 1.0,
        module: module.to_string(),
        field_type: PerfEventSpanType::Span,
        name: name.to_string(),
        duration_ms,
        ok: true,
        size_bytes: None,
        count: None,
        detail: None,
    })
}

fn span_at(ts_ms: f64) -> PerfEvent {
    span("tools", "t", 10.0, ts_ms)
}

/// UT for the window parser
/// # Brief
/// Parse the three units and reject malformed values.
#[test]
fn ut_parse_window_accepts_units_and_rejects_malformed() {
    assert_eq!(Some(30_000), parse_window("30s"));
    assert_eq!(Some(600_000), parse_window("10m"));
    assert_eq!(Some(3_600_000), parse_window("1h"));
    for rejected in ["abc", "10x", "", "10", "m10", "-5s", "0s", "1.5h", " 10m"] {
        assert_eq!(None, parse_window(rejected), "{rejected:?}");
    }
}

/// UT for the window filter
/// # Brief
/// A 500-second window from now keeps only the events inside the window.
#[test]
fn ut_query_timeline_filters_by_window() {
    let events: Vec<PerfEvent> = (1..=6)
        .map(|index| span_at(f64::from(index) * 100_000.0))
        .collect();
    let response = query_timeline(&events, Some("500s"), None, 1_000_000.0);
    assert_eq!(2, response.events.len());
    assert_eq!(2.0, response.total);
}

/// UT for the invalid window fallback
/// # Brief
/// A malformed window returns all events without filtering.
#[test]
fn ut_query_timeline_with_invalid_window_returns_everything() {
    let events: Vec<PerfEvent> = (1..=6).map(|index| span_at(f64::from(index) * 100.0)).collect();
    let response = query_timeline(&events, Some("abc"), None, 1000.0);
    assert_eq!(6, response.events.len());
    assert_eq!(6.0, response.total);
}

/// UT for the default limit
/// # Brief
/// Sixty events without a limit return the last fifty with the total before truncation.
#[test]
fn ut_query_timeline_defaults_to_the_last_fifty() {
    let events: Vec<PerfEvent> = (0..60u32)
        .map(|index| span_at(f64::from(index)))
        .collect();
    let response = query_timeline(&events, None, None, 1000.0);
    assert_eq!(50, response.events.len());
    assert_eq!(60.0, response.total);
}

/// UT for the truncation
/// # Brief
/// Five events with a limit of two return the last two with the total before truncation.
#[test]
fn ut_query_timeline_takes_the_last_n_events() {
    let events: Vec<PerfEvent> = (1..=5).map(|index| span_at(f64::from(index) * 100.0)).collect();
    let response = query_timeline(&events, None, Some(2), 1000.0);
    assert_eq!(2, response.events.len());
    assert_eq!(5.0, response.total);
    // 取最后两条（400 与 500），时间正序保留。
    let last = response.events;
    assert_eq!(Some(&serde_json::json!(400.0)), serde_json::to_value(&last[0]).unwrap().get("ts"));
    assert_eq!(Some(&serde_json::json!(500.0)), serde_json::to_value(&last[1]).unwrap().get("ts"));
}

/// UT for the limit cap
/// # Brief
/// A limit above two hundred is capped and still reports the full total.
#[test]
fn ut_query_timeline_caps_the_limit_at_two_hundred() {
    let events: Vec<PerfEvent> = (0..250u32)
        .map(|index| span_at(f64::from(index)))
        .collect();
    let response = query_timeline(&events, None, Some(1000), 1000.0);
    assert_eq!(200, response.events.len());
    assert_eq!(250.0, response.total);
}

/// UT for the empty window
/// # Brief
/// A window that contains nothing returns an empty list with zero total.
#[test]
fn ut_query_timeline_with_empty_window_returns_nothing() {
    let events = vec![span_at(100.0)];
    let response = query_timeline(&events, Some("1s"), None, 100_000.0);
    assert!(response.events.is_empty());
    assert_eq!(0.0, response.total);
}

/// UT for the window overflow
/// # Brief
/// Digit counts whose product would overflow u64 degrade to no filtering
/// instead of panicking (debug) or wrapping (release).
#[test]
fn ut_parse_window_degrades_on_overflow() {
    assert_eq!(None, parse_window("18446744073709552s"));
    assert_eq!(None, parse_window("184467440737095517h"));
    // 临界内仍正常。
    assert_eq!(Some(18_446_744_073_709_551_000), parse_window("18446744073709551s"));
}
