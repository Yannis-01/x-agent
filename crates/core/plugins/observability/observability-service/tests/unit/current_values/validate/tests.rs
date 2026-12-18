//! 数据点缓冲的单元测试。由 `src/current_values/validate.rs` 经 `#[cfg(test)]` 与 `#[path]` 挂接。
//! 期望值来自变更 observability-current-values-p1 的 design.md「Test Design」。

use super::{Point, PointBuffer};
use observability_service_contracts::registry::{
    AttributeDefinition, AttributeUsage, InstrumentKind, MetricDefinition, NumberType,
    OTHER_DIMENSION_VALUE,
};
use observability_service_contracts::{AttributeValue, CurrentValue, ObserveError, ValueObserver};
use std::{
    borrow::Cow,
    sync::atomic::{AtomicBool, AtomicU64},
};

static I64_GAUGE: MetricDefinition = MetricDefinition {
    name: "test.buffer.i64",
    kind: InstrumentKind::ObservableGauge,
    number: NumberType::I64,
    unit: "{item}",
    description: "Fixture i64 gauge for the buffer.",
    dimensions: &[],
};
const SSE_DEF: AttributeDefinition = AttributeDefinition {
    name: "transport",
    usage: AttributeUsage::Dimension,
    values: &["sse"],
    description: "Fixture transport dimension.",
};
static SSE: AttributeDefinition = SSE_DEF;
static SSE_DIMS: &[&AttributeDefinition] = &[&SSE];
static WITH_TRANSPORT: MetricDefinition = MetricDefinition {
    name: "test.buffer.transport",
    kind: InstrumentKind::ObservableGauge,
    number: NumberType::U64,
    unit: "{item}",
    description: "Fixture gauge with one dimension.",
    dimensions: &[SSE_DEF],
};

#[derive(Default)]
struct State {
    revoked: AtomicBool,
    violations: AtomicU64,
}

fn buffer<'a, 'd: 'a>(
    metric: &'static MetricDefinition,
    dimensions: &'d [&'static AttributeDefinition],
    limit: usize,
    state: &'a State,
) -> PointBuffer<'a> {
    PointBuffer::new(metric, dimensions, &state.revoked, limit, &state.violations).unwrap()
}

fn text(values: &[&'static str]) -> Vec<AttributeValue> {
    values
        .iter()
        .map(|value| AttributeValue::Text(Cow::Borrowed(*value)))
        .collect()
}

/// UT for rejecting a value of the wrong number type
/// # Brief
/// Submit a `U64` value to the buffer of an `i64` entry.
#[test]
fn ut_number_type_mismatch_is_rejected() {
    let state = State::default();
    let mut buffer = buffer(&I64_GAUGE, &[], 1024, &state);
    assert_eq!(
        Err(ObserveError::NumberTypeMismatch {
            expected: NumberType::I64,
            actual: NumberType::U64,
        }),
        buffer.observe(CurrentValue::U64(1), &[])
    );
}

/// UT for rejecting a point with too few dimension values
/// # Brief
/// Submit a point without dimension values to a buffer that declares one dimension.
#[test]
fn ut_missing_dimension_value_is_rejected() {
    let state = State::default();
    let mut buffer = buffer(&WITH_TRANSPORT, SSE_DIMS, 1024, &state);
    assert_eq!(
        Err(ObserveError::DimensionCount {
            expected: 1,
            actual: 0,
        }),
        buffer.observe(CurrentValue::U64(1), &[])
    );
}

/// UT for rejecting a point with too many dimension values
/// # Brief
/// Submit a point with two dimension values to a buffer that declares one dimension.
#[test]
fn ut_extra_dimension_value_is_rejected() {
    let state = State::default();
    let mut buffer = buffer(&WITH_TRANSPORT, SSE_DIMS, 1024, &state);
    assert_eq!(
        Err(ObserveError::DimensionCount {
            expected: 1,
            actual: 2,
        }),
        buffer.observe(CurrentValue::U64(1), &text(&["sse", "native_websocket"]))
    );
}

/// UT for the per-callback point limit
/// # Brief
/// Submit 1025 points to a buffer with the default limit of 1024.
#[test]
fn ut_points_beyond_limit_are_rejected() {
    let state = State::default();
    let mut buffer = buffer(&I64_GAUGE, &[], 1024, &state);
    for _ in 0..1024 {
        buffer.observe(CurrentValue::I64(1), &[]).unwrap();
    }
    assert_eq!(
        Err(ObserveError::TooManyPoints),
        buffer.observe(CurrentValue::I64(1), &[])
    );
}

/// UT for exporting the accepted points after the limit is hit
/// # Brief
/// Ignore the limit error, return the buffer and count the accepted points.
#[test]
fn ut_points_after_the_limit_are_still_exported() {
    let state = State::default();
    let mut buffer = buffer(&I64_GAUGE, &[], 1024, &state);
    for _ in 0..1025 {
        let _ = buffer.observe(CurrentValue::I64(1), &[]);
    }
    let points: Vec<Point> = buffer.into_points();
    assert_eq!(1024, points.len());
}

/// UT for folding an empty dimension value
/// # Brief
/// Submit an empty transport value to a buffer that only allows `sse`.
#[test]
fn ut_empty_dimension_value_folds_to_other() {
    let state = State::default();
    let mut buffer = buffer(&WITH_TRANSPORT, SSE_DIMS, 1024, &state);
    buffer.observe(CurrentValue::U64(1), &text(&[""])).unwrap();
    let points = buffer.into_points();
    assert_eq!(1, points.len());
    assert_eq!(
        vec![(
            "transport",
            AttributeValue::Text(Cow::Borrowed(OTHER_DIMENSION_VALUE))
        )],
        points[0].dimensions
    );
    assert_eq!(
        1,
        state.violations.load(std::sync::atomic::Ordering::SeqCst)
    );
}

/// UT for rejecting points of a revoked registration
/// # Brief
/// Mark the registration revoked and submit one point.
#[test]
fn ut_revoked_registration_rejects_points() {
    let state = State::default();
    state
        .revoked
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let mut buffer = buffer(&I64_GAUGE, &[], 1024, &state);
    assert_eq!(
        Err(ObserveError::Revoked),
        buffer.observe(CurrentValue::I64(1), &[])
    );
}
