//! 当前值登记核心的单元测试：夹具条目、真实 Meter 与真实的调用方 Fiber。
//! 由 `src/current_values/mod.rs` 经 `#[cfg(test)]` 与 `#[path]` 挂接。
//! 期望值来自变更 observability-current-values-p1 的 design.md「Test Design」。

#[path = "../../../tests/support/meter.rs"]
pub(super) mod meter;

use crate::current_values::{CurrentValuesCore, CurrentValuesLimits};
use cordis_plugin_sdk::{
    Context, FiberHandle, GenerationCancellation, Plugin, PluginRunContext, ResourceError, Runtime,
};
use observability_service_contracts::registry::{
    AttributeDefinition, AttributeUsage, InstrumentKind, MetricDefinition, NumberType,
};
use observability_service_contracts::{
    AttributeValue, CurrentValue, CurrentValueCallback, Registration, RegistrationError,
};
use std::{
    borrow::Cow,
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
};

static GAUGE_I64: MetricDefinition = MetricDefinition {
    name: "test.gauge.i64",
    kind: InstrumentKind::ObservableGauge,
    number: NumberType::I64,
    unit: "{item}",
    description: "Fixture i64 gauge.",
    dimensions: &[],
};
pub(super) static GAUGE_U64: MetricDefinition = MetricDefinition {
    name: "test.gauge.u64",
    kind: InstrumentKind::ObservableGauge,
    number: NumberType::U64,
    unit: "{item}",
    description: "Fixture u64 gauge.",
    dimensions: &[],
};
static GAUGE_F64: MetricDefinition = MetricDefinition {
    name: "test.gauge.f64",
    kind: InstrumentKind::ObservableGauge,
    number: NumberType::F64,
    unit: "s",
    description: "Fixture f64 gauge.",
    dimensions: &[],
};
static UP_DOWN: MetricDefinition = MetricDefinition {
    name: "test.up_down",
    kind: InstrumentKind::ObservableUpDownCounter,
    number: NumberType::I64,
    unit: "{connection}",
    description: "Fixture up-down counter.",
    dimensions: &[],
};
pub(super) const TRANSPORT_DEF: AttributeDefinition = AttributeDefinition {
    name: "transport",
    usage: AttributeUsage::Dimension,
    values: &["native_websocket", "sse"],
    description: "Fixture transport dimension.",
};
pub(super) static TRANSPORT: AttributeDefinition = TRANSPORT_DEF;
static RUNTIME: AttributeDefinition = AttributeDefinition {
    name: "runtime",
    usage: AttributeUsage::Dimension,
    values: &["rust"],
    description: "Fixture runtime dimension.",
};
pub(super) static GAUGE_TRANSPORT: MetricDefinition = MetricDefinition {
    name: "test.gauge.transport",
    kind: InstrumentKind::ObservableGauge,
    number: NumberType::U64,
    unit: "{item}",
    description: "Fixture gauge with a transport dimension.",
    dimensions: &[TRANSPORT_DEF],
};

macro_rules! caller_plugin {
    ($name:ident) => {
        struct $name {
            tx: mpsc::Sender<(Context, GenerationCancellation)>,
        }
        impl Plugin for $name {
            type Config = ();
            type Input = ();
            type PrepareError = Infallible;
            type ApplyError = ResourceError;
            fn name(&self) -> &str {
                stringify!($name)
            }
            fn prepare(&self, _: ()) -> Result<(), Infallible> {
                Ok(())
            }
            async fn apply(&self, context: PluginRunContext, _: &()) -> Result<(), ResourceError> {
                let _ = self
                    .tx
                    .send((context.context().clone(), context.cancellation()));
                Ok(())
            }
        }
    };
}
caller_plugin!(Provider);
caller_plugin!(CallerA);
caller_plugin!(CallerB);

type Exported = opentelemetry_sdk::metrics::data::ResourceMetrics;

pub(super) struct Harness {
    _runtime: Runtime,
    pub(super) provider: FiberHandle,
    caller_a: FiberHandle,
    pub(super) caller: Context,
    other_caller: Context,
    pub(super) core: Arc<CurrentValuesCore>,
    fixture: Option<meter::MeterFixture>,
}

pub(super) async fn harness(with_meter: bool, limits: CurrentValuesLimits) -> Harness {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let (provider_tx, provider_rx) = mpsc::channel();
    let (caller_tx, caller_rx) = mpsc::channel();
    let (other_tx, other_rx) = mpsc::channel();
    let provider = context
        .plugin(Provider { tx: provider_tx }, ())
        .await
        .unwrap();
    let caller_a = context.plugin(CallerA { tx: caller_tx }, ()).await.unwrap();
    context.plugin(CallerB { tx: other_tx }, ()).await.unwrap();
    let (_, cancellation) = provider_rx.recv().unwrap();
    let (caller, _) = caller_rx.recv().unwrap();
    let (other_caller, _) = other_rx.recv().unwrap();
    let fixture = with_meter.then(meter::MeterFixture::new);
    let meter = fixture.as_ref().map(meter::MeterFixture::meter);
    let core = Arc::new(CurrentValuesCore::new(meter, cancellation, limits));
    Harness {
        _runtime: runtime,
        provider,
        caller_a,
        caller,
        other_caller,
        core,
        fixture,
    }
}

impl Harness {
    pub(super) fn collect(&self) -> Exported {
        self.fixture.as_ref().expect("meter").collect()
    }
}

fn text(dimensions: &[&'static str]) -> Vec<AttributeValue> {
    dimensions
        .iter()
        .map(|value| AttributeValue::Text(Cow::Borrowed(*value)))
        .collect()
}

pub(super) fn fixed(
    values: &'static [(CurrentValue, &'static [&'static str])],
) -> CurrentValueCallback {
    Arc::new(move |observer| {
        for (value, dimensions) in values {
            observer.observe(*value, &text(dimensions))?;
        }
        Ok(())
    })
}

pub(super) fn noop() -> CurrentValueCallback {
    Arc::new(|_| Ok(()))
}

pub(super) fn gauge(
    core: &Arc<CurrentValuesCore>,
    caller: &Context,
    metric: &'static MetricDefinition,
    dimensions: &[&'static AttributeDefinition],
    callback: CurrentValueCallback,
) -> Result<Registration, RegistrationError> {
    core.register(
        caller,
        metric,
        InstrumentKind::ObservableGauge,
        dimensions,
        callback,
    )
}

fn up_down(
    core: &Arc<CurrentValuesCore>,
    caller: &Context,
    metric: &'static MetricDefinition,
    callback: CurrentValueCallback,
) -> Result<Registration, RegistrationError> {
    core.register(
        caller,
        metric,
        InstrumentKind::ObservableUpDownCounter,
        &[],
        callback,
    )
}

fn point(metrics: &Exported, name: &str) -> f64 {
    let (_, points) = meter::points(metrics, name);
    assert_eq!(1, points.len(), "{name}: {points:?}");
    points[0].value
}

fn attributes(metrics: &Exported, name: &str) -> Vec<(String, String)> {
    let (_, points) = meter::points(metrics, name);
    assert_eq!(1, points.len(), "{name}: {points:?}");
    points[0].attributes.clone()
}

/// UT for exporting an i64 gauge point
/// # Brief
/// Register a gauge that observes `I64(7)`, collect once and read the exported point.
#[tokio::test]
async fn ut_i64_gauge_point_is_exported() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let _registration = gauge(
        &h.core,
        &h.caller,
        &GAUGE_I64,
        &[],
        fixed(&[(CurrentValue::I64(7), &[])]),
    )
    .unwrap();
    let exported = h.collect();
    assert_eq!("{item}", meter::points(&exported, "test.gauge.i64").0);
    assert_eq!(7.0, point(&exported, "test.gauge.i64"));
    assert!(attributes(&exported, "test.gauge.i64").is_empty());
}

/// UT for exporting u64 and f64 gauge points
/// # Brief
/// Register `U64(9)` and `F64(1.5)` on two gauges, collect once and read both points.
#[tokio::test]
async fn ut_u64_and_f64_gauge_points_are_exported() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let _a = gauge(
        &h.core,
        &h.caller,
        &GAUGE_U64,
        &[],
        fixed(&[(CurrentValue::U64(9), &[])]),
    )
    .unwrap();
    let _b = gauge(
        &h.core,
        &h.caller,
        &GAUGE_F64,
        &[],
        fixed(&[(CurrentValue::F64(1.5), &[])]),
    )
    .unwrap();
    let exported = h.collect();
    assert_eq!(9.0, point(&exported, "test.gauge.u64"));
    assert_eq!(1.5, point(&exported, "test.gauge.f64"));
}

/// UT for exporting an up-down counter point
/// # Brief
/// Register an up-down counter that observes `I64(-2)`, collect once and read the point and unit.
#[tokio::test]
async fn ut_up_down_counter_point_is_exported() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let _registration = up_down(
        &h.core,
        &h.caller,
        &UP_DOWN,
        fixed(&[(CurrentValue::I64(-2), &[])]),
    )
    .unwrap();
    let exported = h.collect();
    assert_eq!(-2.0, point(&exported, "test.up_down"));
    assert_eq!("{connection}", meter::points(&exported, "test.up_down").0);
}

/// UT for calling the callback once per collection
/// # Brief
/// Register a counting callback, collect twice and compare the call count.
#[tokio::test]
async fn ut_callback_runs_once_per_collection() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let _registration = gauge(
        &h.core,
        &h.caller,
        &GAUGE_U64,
        &[],
        Arc::new(move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }),
    )
    .unwrap();
    h.collect();
    h.collect();
    assert_eq!(2, calls.load(Ordering::SeqCst));
}

/// UT for a cycle without an observed point
/// # Brief
/// Register a callback that observes nothing, collect once and check that nothing is exported.
#[tokio::test]
async fn ut_cycle_without_observed_point_exports_nothing() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let _registration = gauge(&h.core, &h.caller, &GAUGE_U64, &[], noop()).unwrap();
    let exported = h.collect();
    assert!(meter::points(&exported, "test.gauge.u64").1.is_empty());
    assert_eq!(0, h.core.stats().callback_failures);
}

/// UT for a callback that returns an error
/// # Brief
/// The callback submits one point and then fails; collect once and check the export and counters.
#[tokio::test]
async fn ut_callback_error_drops_its_points_and_counts() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let _registration = gauge(
        &h.core,
        &h.caller,
        &GAUGE_U64,
        &[],
        Arc::new(|observer| {
            observer.observe(CurrentValue::U64(1), &[])?;
            Err("boom".into())
        }),
    )
    .unwrap();
    let exported = h.collect();
    assert!(meter::points(&exported, "test.gauge.u64").1.is_empty());
    assert_eq!(1.0, point(&exported, "obs.subscriber.error"));
    assert_eq!(1, h.core.stats().callback_failures);
}

/// UT for a callback that panics
/// # Brief
/// The callback panics before observing; collect once and check the export and counters.
#[tokio::test]
async fn ut_callback_panic_drops_its_points_and_counts() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let _registration = gauge(
        &h.core,
        &h.caller,
        &GAUGE_U64,
        &[],
        Arc::new(|_| panic!("fixture panic")),
    )
    .unwrap();
    let exported = h.collect();
    assert!(meter::points(&exported, "test.gauge.u64").1.is_empty());
    assert_eq!(1.0, point(&exported, "obs.subscriber.error"));
    assert_eq!(1, h.core.stats().callback_failures);
}

/// UT for isolating a failing callback
/// # Brief
/// Register a panicking callback and a working one on the same entry, collect once and read the export.
#[tokio::test]
async fn ut_failing_callback_does_not_affect_other_registrations() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let _first = gauge(
        &h.core,
        &h.caller,
        &GAUGE_I64,
        &[],
        Arc::new(|_| panic!("fixture panic")),
    )
    .unwrap();
    let _second = gauge(
        &h.core,
        &h.caller,
        &GAUGE_I64,
        &[],
        fixed(&[(CurrentValue::I64(3), &[])]),
    )
    .unwrap();
    let exported = h.collect();
    assert_eq!(3.0, point(&exported, "test.gauge.i64"));
    assert_eq!(1, h.core.stats().callback_failures);
}

/// UT for folding an unlisted dimension value
/// # Brief
/// Observe `transport=carrier` on an entry that only allows `sse` and `native_websocket`.
#[tokio::test]
async fn ut_unlisted_dimension_value_folds_to_other_and_counts() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let _registration = gauge(
        &h.core,
        &h.caller,
        &GAUGE_TRANSPORT,
        &[&TRANSPORT],
        fixed(&[(CurrentValue::U64(1), &["carrier"])]),
    )
    .unwrap();
    let exported = h.collect();
    assert_eq!(
        vec![("transport".to_owned(), "other".to_owned())],
        attributes(&exported, "test.gauge.transport")
    );
    assert_eq!(1, h.core.stats().schema_violations);
}

/// UT for exporting a registered dimension value unchanged
/// # Brief
/// Observe `transport=sse` and read the exported dimension.
#[tokio::test]
async fn ut_registered_dimension_value_is_exported_unchanged() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let _registration = gauge(
        &h.core,
        &h.caller,
        &GAUGE_TRANSPORT,
        &[&TRANSPORT],
        fixed(&[(CurrentValue::U64(1), &["sse"])]),
    )
    .unwrap();
    let exported = h.collect();
    assert_eq!(
        vec![("transport".to_owned(), "sse".to_owned())],
        attributes(&exported, "test.gauge.transport")
    );
    assert_eq!(0, h.core.stats().schema_violations);
}

/// UT for rejecting a duplicate point in one cycle
/// # Brief
/// Two registrations on the same entry observe `transport=sse`; only the first point is exported.
#[tokio::test]
async fn ut_duplicate_point_in_one_cycle_is_rejected_and_counted() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let _first = gauge(
        &h.core,
        &h.caller,
        &GAUGE_TRANSPORT,
        &[&TRANSPORT],
        fixed(&[(CurrentValue::U64(1), &["sse"])]),
    )
    .unwrap();
    let _second = gauge(
        &h.core,
        &h.caller,
        &GAUGE_TRANSPORT,
        &[&TRANSPORT],
        fixed(&[(CurrentValue::U64(2), &["sse"])]),
    )
    .unwrap();
    let exported = h.collect();
    assert_eq!(1, meter::points(&exported, "test.gauge.transport").1.len());
    assert_eq!(1.0, point(&exported, "test.gauge.transport"));
    assert_eq!(1, h.core.stats().schema_violations);
}

/// UT for exporting points with different dimensions
/// # Brief
/// Two registrations observe different transport values; both points are exported.
#[tokio::test]
async fn ut_points_with_different_dimensions_are_both_exported() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let _first = gauge(
        &h.core,
        &h.caller,
        &GAUGE_TRANSPORT,
        &[&TRANSPORT],
        fixed(&[(CurrentValue::U64(1), &["sse"])]),
    )
    .unwrap();
    let _second = gauge(
        &h.core,
        &h.caller,
        &GAUGE_TRANSPORT,
        &[&TRANSPORT],
        fixed(&[(CurrentValue::U64(2), &["native_websocket"])]),
    )
    .unwrap();
    let exported = h.collect();
    assert_eq!(2, meter::points(&exported, "test.gauge.transport").1.len());
    assert_eq!(0, h.core.stats().schema_violations);
}

/// UT for rejecting the up-down-counter method on a gauge entry
/// # Brief
/// Register a gauge entry through the up-down-counter method and read the error.
#[tokio::test]
async fn ut_gauge_entry_rejects_up_down_counter_method() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let error = h
        .core
        .register(
            &h.caller,
            &GAUGE_I64,
            InstrumentKind::ObservableUpDownCounter,
            &[],
            noop(),
        )
        .unwrap_err();
    assert_eq!(
        RegistrationError::KindMismatch {
            metric: "test.gauge.i64",
            expected: InstrumentKind::ObservableGauge,
            requested: InstrumentKind::ObservableUpDownCounter,
        },
        error
    );
}

/// UT for rejecting the gauge method on an up-down-counter entry
/// # Brief
/// Register an up-down-counter entry through the gauge method and read the error.
#[tokio::test]
async fn ut_up_down_counter_entry_rejects_gauge_method() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let error = gauge(&h.core, &h.caller, &UP_DOWN, &[], noop()).unwrap_err();
    assert_eq!(
        RegistrationError::KindMismatch {
            metric: "test.up_down",
            expected: InstrumentKind::ObservableUpDownCounter,
            requested: InstrumentKind::ObservableGauge,
        },
        error
    );
}

/// UT for accepting a matching gauge registration
/// # Brief
/// Register a gauge entry through the gauge method and check the handle and the live count.
#[tokio::test]
async fn ut_gauge_registration_is_accepted() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let registration = gauge(&h.core, &h.caller, &GAUGE_I64, &[], noop()).unwrap();
    assert!(registration.is_active());
    assert_eq!(1, h.core.stats().live_registrations);
}

/// UT for accepting a matching up-down-counter registration
/// # Brief
/// Register an up-down-counter entry through its method and check the live count.
#[tokio::test]
async fn ut_up_down_counter_registration_is_accepted() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let _registration = up_down(&h.core, &h.caller, &UP_DOWN, noop()).unwrap();
    assert_eq!(1, h.core.stats().live_registrations);
}

/// UT for rejecting a dimension outside the entry
/// # Brief
/// Register an entry without dimensions while declaring the `runtime` attribute.
#[tokio::test]
async fn ut_dimension_outside_the_entry_is_rejected() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let error = gauge(&h.core, &h.caller, &GAUGE_I64, &[&RUNTIME], noop()).unwrap_err();
    assert_eq!(
        RegistrationError::UnknownDimension {
            metric: "test.gauge.i64",
            attribute: "runtime",
        },
        error
    );
}

/// UT for accepting a registered dimension
/// # Brief
/// Register an entry that lists `transport` while declaring the `transport` attribute.
#[tokio::test]
async fn ut_registered_dimension_is_accepted() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let registration = gauge(&h.core, &h.caller, &GAUGE_TRANSPORT, &[&TRANSPORT], noop()).unwrap();
    assert!(registration.is_active());
}

/// UT for revoking a registration when its caller unloads
/// # Brief
/// Register from a caller plugin, unload that plugin and check the handle and the next collection.
#[tokio::test]
async fn ut_caller_unload_revokes_registration() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let registration = gauge(
        &h.core,
        &h.caller,
        &GAUGE_U64,
        &[],
        Arc::new(move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }),
    )
    .unwrap();
    h.caller_a.dispose().await.unwrap();
    assert!(!registration.is_active());
    h.collect();
    assert_eq!(0, calls.load(Ordering::SeqCst));
}

/// UT for the per-plugin registration cap
/// # Brief
/// With a per-plugin limit of 2, register three gauges from one plugin.
#[tokio::test]
async fn ut_registrations_per_plugin_are_capped() {
    let limits = CurrentValuesLimits {
        per_plugin: 2,
        ..CurrentValuesLimits::default()
    };
    let h = harness(true, limits).await;
    let _first = gauge(&h.core, &h.caller, &GAUGE_U64, &[], noop()).unwrap();
    let _second = gauge(&h.core, &h.caller, &GAUGE_U64, &[], noop()).unwrap();
    assert_eq!(
        RegistrationError::Capacity,
        gauge(&h.core, &h.caller, &GAUGE_U64, &[], noop()).unwrap_err()
    );
}

/// UT for reusing capacity after a revocation
/// # Brief
/// With a per-plugin limit of 2, revoke one registration and register again.
#[tokio::test]
async fn ut_revocation_frees_capacity_for_a_new_registration() {
    let limits = CurrentValuesLimits {
        per_plugin: 2,
        ..CurrentValuesLimits::default()
    };
    let h = harness(true, limits).await;
    let first = gauge(&h.core, &h.caller, &GAUGE_U64, &[], noop()).unwrap();
    let _second = gauge(&h.core, &h.caller, &GAUGE_U64, &[], noop()).unwrap();
    first.revoke();
    gauge(&h.core, &h.caller, &GAUGE_U64, &[], noop()).unwrap();
}

/// UT for the per-generation registration cap
/// # Brief
/// With a generation limit of 3, fill it from one plugin and register from another.
#[tokio::test]
async fn ut_registrations_per_generation_are_capped() {
    let limits = CurrentValuesLimits {
        total: 3,
        ..CurrentValuesLimits::default()
    };
    let h = harness(true, limits).await;
    let held: Vec<Registration> = (0..3)
        .map(|_| gauge(&h.core, &h.caller, &GAUGE_U64, &[], noop()).unwrap())
        .collect();
    assert_eq!(3, held.len());
    assert_eq!(
        RegistrationError::Capacity,
        gauge(&h.core, &h.other_caller, &GAUGE_U64, &[], noop()).unwrap_err()
    );
}

/// UT for the default limits
/// # Brief
/// Read the default limits and compare them with the design values.
#[test]
fn ut_default_limits_match_the_design() {
    let limits = CurrentValuesLimits::default();
    assert_eq!(4096, limits.per_plugin);
    assert_eq!(65536, limits.total);
    assert_eq!(1024, limits.points_per_callback);
}

/// UT for an explicit revocation
/// # Brief
/// Revoke a registration, collect once and check the live count and the callback count.
#[tokio::test]
async fn ut_explicit_revoke_stops_the_callback_and_decrements_live_count() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let registration = gauge(
        &h.core,
        &h.caller,
        &GAUGE_U64,
        &[],
        Arc::new(move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }),
    )
    .unwrap();
    assert_eq!(1, h.core.stats().live_registrations);
    registration.revoke();
    assert_eq!(0, h.core.stats().live_registrations);
    h.collect();
    assert_eq!(0, calls.load(Ordering::SeqCst));
}

/// UT for invalidating registrations when the provider generation retires
/// # Brief
/// Register once, unload the plugin that owns the generation and check the handle.
#[tokio::test]
async fn ut_retired_generation_invalidates_registrations() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let registration = gauge(&h.core, &h.caller, &GAUGE_U64, &[], noop()).unwrap();
    h.provider.dispose().await.unwrap();
    assert!(!registration.is_active());
}

/// UT for rejecting a registration made during collection
/// # Brief
/// A callback registers another gauge from inside the collection and reports the result.
#[tokio::test]
async fn ut_registration_inside_collection_callback_is_rejected() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let outcome = Arc::new(Mutex::new(None));
    let core = h.core.clone();
    let caller = h.caller.clone();
    let sink = outcome.clone();
    let _registration = gauge(
        &h.core,
        &h.caller,
        &GAUGE_U64,
        &[],
        Arc::new(move |_| {
            let result = gauge(&core, &caller, &GAUGE_I64, &[], noop());
            *sink.lock().unwrap() = Some(result.map(|_| ()));
            Ok(())
        }),
    )
    .unwrap();
    h.collect();
    assert_eq!(
        Some(Err(RegistrationError::Reentrant)),
        outcome.lock().unwrap().take()
    );
}

/// UT for accepting a registration without an export meter
/// # Brief
/// Build the core without a meter and register one gauge.
#[tokio::test]
async fn ut_registration_without_export_meter_is_accepted() {
    let h = harness(false, CurrentValuesLimits::default()).await;
    let _registration = gauge(&h.core, &h.caller, &GAUGE_U64, &[], noop()).unwrap();
    assert_eq!(1, h.core.stats().live_registrations);
}

/// UT for the statistics of accepted and rejected registrations
/// # Brief
/// Accept one gauge registration and reject one up-down-counter registration on a gauge entry.
#[tokio::test]
async fn ut_stats_reflect_accepted_and_rejected_registrations() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let _registration = gauge(&h.core, &h.caller, &GAUGE_U64, &[], noop()).unwrap();
    assert!(gauge(&h.core, &h.caller, &UP_DOWN, &[], noop()).is_err());
    let stats = h.core.stats();
    assert_eq!(1, stats.live_registrations);
    assert_eq!(1, stats.rejected_registrations);
}

/// UT for dropping a registration inside its own callback
/// # Brief
/// The callback drops its own handle while the collection is running on this thread.
#[tokio::test]
async fn ut_dropping_a_registration_inside_its_own_callback_revokes_it() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let held: Arc<Mutex<Option<Registration>>> = Arc::new(Mutex::new(None));
    let slot = held.clone();
    let registration = gauge(
        &h.core,
        &h.caller,
        &GAUGE_U64,
        &[],
        Arc::new(move |_| {
            let held = slot.lock().unwrap().take();
            drop(held);
            Ok(())
        }),
    )
    .unwrap();
    *held.lock().unwrap() = Some(registration);
    h.collect();
    assert_eq!(0, h.core.stats().live_registrations);
}

/// UT for revoking a registration while a collection is running
/// # Brief
/// The callback waits while another thread revokes its registration, then both sides finish.
#[tokio::test]
async fn ut_revoke_during_collection_is_safe() {
    let h = harness(true, CurrentValuesLimits::default()).await;
    let (started_tx, started_rx) = mpsc::channel::<()>();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let started_tx = Mutex::new(started_tx);
    let done_rx = Mutex::new(done_rx);
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let registration = gauge(
        &h.core,
        &h.caller,
        &GAUGE_U64,
        &[],
        Arc::new(move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
            started_tx.lock().unwrap().send(()).unwrap();
            done_rx.lock().unwrap().recv().unwrap();
            Ok(())
        }),
    )
    .unwrap();
    let held = Mutex::new(Some(registration));
    let thread = std::thread::spawn(move || {
        started_rx.recv().unwrap();
        let held = held.into_inner().unwrap();
        if let Some(registration) = held {
            registration.revoke();
        }
        done_tx.send(()).unwrap();
    });
    h.collect();
    thread.join().unwrap();
    h.collect();
    assert_eq!(1, calls.load(Ordering::SeqCst));
}
