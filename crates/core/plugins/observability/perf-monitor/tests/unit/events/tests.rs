//! 事件构造的单元测试：sample 线上形状与字段口径。期望值来自 old_perf.md §2。
//! span/counter/mark 的查询侧测试直接构造 core-wire DTO（见 timeline/hotspots 测试）。

use crate::events::{PerfEvent, build_sample};

/// UT for the sample wire shape
/// # Brief
/// Serialize a sample event and compare module, pid, heap zeros and the omitted lag key.
#[test]
fn ut_build_sample_matches_the_legacy_wire_shape() {
    let event = build_sample(1734777600000.0, 4321, 134217728, 12);
    let json = serde_json::to_value(&event).expect("sample serializes");
    let sample = json.as_object().expect("sample is an object");
    assert_eq!(Some(&serde_json::json!("sample")), sample.get("type"));
    assert_eq!(Some(&serde_json::json!("process")), sample.get("module"));
    assert_eq!(Some(&serde_json::json!(1734777600000.0)), sample.get("ts"));
    assert_eq!(Some(&serde_json::json!(4321.0)), sample.get("pid"));
    assert_eq!(Some(&serde_json::json!(134217728.0)), sample.get("rss"));
    assert_eq!(Some(&serde_json::json!(12.0)), sample.get("cpuPct"));
    for key in ["heapUsed", "heapTotal", "external", "arrayBuffers"] {
        assert_eq!(Some(&serde_json::json!(0.0)), sample.get(key), "{key}");
    }
    assert!(!sample.contains_key("eventLoopLagMs"));
    assert!(!sample.contains_key("sessionId"));
}

/// UT for pid and ts propagation
/// # Brief
/// Build a sample and check that pid and ts are carried into the wire object.
#[test]
fn ut_build_sample_carries_ts_and_pid() {
    let json = serde_json::to_value(build_sample(5.0, 77, 10, 0)).unwrap();
    let object = json.as_object().expect("event is an object");
    assert_eq!(Some(&serde_json::json!(77.0)), object.get("pid"));
    assert!(object.contains_key("ts"));
}

/// UT for the event enum variants
/// # Brief
/// The PerfEvent enum still covers the four legacy variants for query compatibility.
#[test]
fn ut_perf_event_covers_the_legacy_variants() {
    let sample: PerfEvent = build_sample(1.0, 1, 1, 0);
    assert!(matches!(sample, PerfEvent::Sample(_)));
    let span = core_wire::responses::perf::PerfEvent::Span(core_wire::responses::perf::PerfEventSpan {
        ts: 1.0,
        session_id: None,
        pid: 1.0,
        module: "tools".to_string(),
        field_type: core_wire::responses::perf::PerfEventSpanType::Span,
        name: "shell".to_string(),
        duration_ms: 2.0,
        ok: true,
        size_bytes: None,
        count: None,
        detail: None,
    });
    assert!(matches!(span, PerfEvent::Span(_)));
    let counter = core_wire::responses::perf::PerfEvent::Counter(
        core_wire::responses::perf::PerfEventCounter {
            ts: 1.0,
            session_id: None,
            pid: 1.0,
            module: "model".to_string(),
            field_type: core_wire::responses::perf::PerfEventCounterType::Counter,
            name: "request".to_string(),
            value: 1.0,
        },
    );
    assert!(matches!(counter, PerfEvent::Counter(_)));
    let mark = core_wire::responses::perf::PerfEvent::Mark(
        core_wire::responses::perf::PerfEventMark {
            ts: 1.0,
            session_id: None,
            pid: 1.0,
            module: "process".to_string(),
            field_type: core_wire::responses::perf::PerfEventMarkType::Mark,
            name: "phase".to_string(),
            detail: None,
        },
    );
    assert!(matches!(mark, PerfEvent::Mark(_)));
}
