//! 热点聚合的单元测试：分组、排序、窗口与截断。期望值来自 old_perf.md §3.5。

use crate::hotspots::query_hotspots;
use core_wire::responses::perf::{
    PerfEvent, PerfEventSpan, PerfEventSpanType,
};

fn build_sample_fixture(ts_ms: f64) -> PerfEvent {
    PerfEvent::Sample(core_wire::responses::perf::PerfEventSample {
        ts: ts_ms,
        session_id: None,
        pid: 1.0,
        module: "process".to_string(),
        field_type: core_wire::responses::perf::PerfEventSampleType::Sample,
        rss: 10.0,
        heap_used: 0.0,
        heap_total: 0.0,
        external: 0.0,
        array_buffers: 0.0,
        cpu_pct: 0.0,
        event_loop_lag_ms: None,
    })
}

fn build_mark_fixture(ts_ms: f64) -> PerfEvent {
    PerfEvent::Mark(core_wire::responses::perf::PerfEventMark {
        ts: ts_ms,
        session_id: None,
        pid: 1.0,
        module: "process".to_string(),
        field_type: core_wire::responses::perf::PerfEventMarkType::Mark,
        name: "phase".to_string(),
        detail: None,
    })
}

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


/// UT for the aggregation
/// # Brief
/// Aggregate three spans in two groups and check count, totals, maxima and the order.
#[test]
fn ut_query_hotspots_aggregates_and_sorts_descending() {
    let events = vec![
        span("fs", "readFile", 45.0, 100.0),
        span("fs", "readFile", 95.0, 200.0),
        span("query", "llm", 1800.0, 300.0),
    ];
    let response = query_hotspots(&events, None, None, 1000.0);
    assert_eq!(2, response.hotspots.len());
    assert_eq!(3.0, response.total_spans);

    let top = &response.hotspots[0];
    assert_eq!("query", top.module);
    assert_eq!("llm", top.name);
    assert_eq!(1.0, top.count);
    assert_eq!(1800.0, top.total_ms);
    assert_eq!(1800.0, top.max_ms);

    let second = &response.hotspots[1];
    assert_eq!("fs", second.module);
    assert_eq!("readFile", second.name);
    assert_eq!(2.0, second.count);
    assert_eq!(140.0, second.total_ms);
    assert_eq!(95.0, second.max_ms);
}

/// UT for the span-only rule
/// # Brief
/// Sample and mark events in the window do not join the aggregation or the span total.
#[test]
fn ut_query_hotspots_ignores_non_span_events() {
    let events = vec![
        build_sample_fixture(100.0),
        span("fs", "readFile", 45.0, 200.0),
        build_mark_fixture(300.0),
    ];
    let response = query_hotspots(&events, None, None, 1000.0);
    assert_eq!(1, response.hotspots.len());
    assert_eq!(1.0, response.total_spans);
}

/// UT for the empty aggregation
/// # Brief
/// No spans in the window yields an empty list with zero total.
#[test]
fn ut_query_hotspots_without_spans_is_empty() {
    let events = vec![build_sample_fixture(100.0)];
    let response = query_hotspots(&events, None, None, 1000.0);
    assert!(response.hotspots.is_empty());
    assert_eq!(0.0, response.total_spans);
}

/// UT for the window filter
/// # Brief
/// Spans outside the window are neither aggregated nor counted.
#[test]
fn ut_query_hotspots_respects_the_window() {
    let events = vec![
        span("fs", "old", 100.0, 100_000.0),
        span("fs", "new", 800.0, 900_000.0),
    ];
    let response = query_hotspots(&events, Some("500s"), None, 1_000_000.0);
    assert_eq!(1, response.hotspots.len());
    assert_eq!("new", response.hotspots[0].name);
    assert_eq!(1.0, response.total_spans);
}

/// UT for the default limit and the cap
/// # Brief
/// Fifty-five groups return twenty rows by default and fifty with a large limit.
#[test]
fn ut_query_hotspots_limits_rows() {
    let events: Vec<PerfEvent> = (0..55u32)
        .map(|index| span("fs", &format!("tool{index}"), f64::from(index) + 1.0, 100.0))
        .collect();
    let response = query_hotspots(&events, None, None, 1000.0);
    assert_eq!(20, response.hotspots.len());
    assert_eq!(55.0, response.total_spans);

    let response = query_hotspots(&events, None, Some(1000), 1000.0);
    assert_eq!(50, response.hotspots.len());
}
