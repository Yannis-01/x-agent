//! 经公开接口验证当前值登记服务的集成测试。
//! 期望值来自变更 observability-current-values-p1 的 design.md「Test Design」。

#[path = "support/mod.rs"]
mod support;

use codeagent_plugin_observability_service::{Activation, CurrentValuesPlugin, Factory};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Runtime};
use observability_service_contracts::registry::{InstrumentKind, MetricId};
use observability_service_contracts::services::CurrentValueRegistrationService;
use observability_service_contracts::{CurrentValueCallback, RegistrationError};
use std::{
    convert::Infallible,
    sync::{Arc, mpsc},
};
use support::meter::MeterFixture;

#[derive(Clone, Copy)]
enum Method {
    Gauge,
    UpDown,
}

/// 在自己的 Fiber 里发起一次登记并把结果交回测试的插件。
struct Registrar {
    metric: MetricId,
    method: Method,
    tx: mpsc::Sender<Result<(), RegistrationError>>,
}

impl Plugin for Registrar {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;
    fn name(&self) -> &str {
        "test.current_values.registrar"
    }
    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<CurrentValueRegistrationService>()
    }
    async fn apply(&self, context: PluginRunContext, _: &()) -> Result<(), ResourceError> {
        let outcome = context
            .get::<CurrentValueRegistrationService>()
            .and_then(|service| {
                service.call(|service, caller| {
                    let callback = noop();
                    match self.method {
                        Method::Gauge => service.register_gauge(caller, self.metric, &[], callback),
                        Method::UpDown => {
                            service.register_up_down_counter(caller, self.metric, &[], callback)
                        }
                    }
                    .map(|_| ())
                })
            });
        let result = match outcome {
            Ok(inner) => inner,
            Err(error) => panic!("service call failed: {error}"),
        };
        let _ = self.tx.send(result);
        Ok(())
    }
}

fn noop() -> CurrentValueCallback {
    Arc::new(|_| Ok(()))
}

async fn activate(config: Option<opentelemetry::metrics::Meter>) -> (Runtime, Activation) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let activation = Factory
        .activate(&runtime.context(), CurrentValuesPlugin, config)
        .await
        .unwrap();
    (runtime, activation)
}

async fn register_from_plugin(
    runtime: &Runtime,
    metric: MetricId,
    method: Method,
) -> Result<(), RegistrationError> {
    let (tx, rx) = mpsc::channel();
    runtime
        .context()
        .plugin(Registrar { metric, method, tx }, ())
        .await
        .unwrap();
    rx.recv().unwrap()
}

fn stats(runtime: &Runtime) -> observability_service_contracts::CurrentValueStats {
    runtime
        .context()
        .get::<CurrentValueRegistrationService>()
        .unwrap()
        .call(|service, _| service.stats())
        .unwrap()
}

/// SDV for publishing the service without an export meter
/// # Brief
/// Mount the component with `None` and look the service up.
#[tokio::test]
async fn sdv_service_is_published_without_export_meter() {
    let (runtime, _activation) = activate(None).await;
    assert!(
        runtime
            .context()
            .get::<CurrentValueRegistrationService>()
            .is_ok()
    );
}

/// SDV for publishing the service with an export meter
/// # Brief
/// Mount the component with a meter and look the service up.
#[tokio::test]
async fn sdv_service_is_published_with_export_meter() {
    let fixture = MeterFixture::new();
    let (runtime, _activation) = activate(Some(fixture.meter())).await;
    assert!(
        runtime
            .context()
            .get::<CurrentValueRegistrationService>()
            .is_ok()
    );
    // 组件挂载后还没有任何导出点。
    let exported = fixture.collect();
    assert!(
        support::meter::points(&exported, "obs.subscriber.error")
            .1
            .is_empty()
    );
}

/// SDV for rejecting a counter entry registered as a gauge
/// # Brief
/// Register `obs.subscriber.error` through `register_gauge` from a mounted plugin.
#[tokio::test]
async fn sdv_counter_entry_cannot_be_registered_as_gauge() {
    let (runtime, _activation) = activate(None).await;
    assert_eq!(
        Err(RegistrationError::KindMismatch {
            metric: "obs.subscriber.error",
            expected: InstrumentKind::Counter,
            requested: InstrumentKind::ObservableGauge,
        }),
        register_from_plugin(&runtime, MetricId::ObsSubscriberError, Method::Gauge).await
    );
}

/// SDV for rejecting a counter entry registered as an up-down counter
/// # Brief
/// Register `obs.schema.violation` through `register_up_down_counter` from a mounted plugin.
#[tokio::test]
async fn sdv_counter_entry_cannot_be_registered_as_up_down_counter() {
    let (runtime, _activation) = activate(None).await;
    assert_eq!(
        Err(RegistrationError::KindMismatch {
            metric: "obs.schema.violation",
            expected: InstrumentKind::Counter,
            requested: InstrumentKind::ObservableUpDownCounter,
        }),
        register_from_plugin(&runtime, MetricId::ObsSchemaViolation, Method::UpDown).await
    );
}

/// SDV for a caller without a fiber
/// # Brief
/// Register from the runtime root context, which owns no fiber.
#[tokio::test]
async fn sdv_caller_without_fiber_cannot_register() {
    let (runtime, _activation) = activate(None).await;
    let result = runtime
        .context()
        .get::<CurrentValueRegistrationService>()
        .unwrap()
        .call(|service, caller| {
            service.register_gauge(caller, MetricId::ObsSubscriberError, &[], noop())
        })
        .unwrap();
    assert_eq!(
        Err(RegistrationError::CallerUnavailable),
        result.map(|_| ())
    );
}

/// SDV for rejecting registrations after retirement
/// # Brief
/// Keep the published service, retire the component and call both registration methods.
#[tokio::test]
async fn sdv_retired_component_rejects_registrations() {
    let (runtime, activation) = activate(None).await;
    let context = runtime.context();
    let service = context
        .get::<CurrentValueRegistrationService>()
        .unwrap()
        .trace(context.clone())
        .original()
        .clone();
    activation.deactivate().await.unwrap();
    assert_eq!(
        Err(RegistrationError::Closed),
        service
            .register_gauge(&context, MetricId::ObsSubscriberError, &[], noop())
            .map(|_| ())
    );
    assert_eq!(
        Err(RegistrationError::Closed),
        service
            .register_up_down_counter(&context, MetricId::ObsSubscriberError, &[], noop())
            .map(|_| ())
    );
}

/// SDV for the initial statistics
/// # Brief
/// Mount the component and read the statistics.
#[tokio::test]
async fn sdv_stats_start_at_zero() {
    let (runtime, _activation) = activate(None).await;
    let stats = stats(&runtime);
    assert_eq!(0, stats.live_registrations);
    assert_eq!(0, stats.rejected_registrations);
    assert_eq!(0, stats.callback_failures);
    assert_eq!(0, stats.schema_violations);
}

/// SDV for counting rejected registrations
/// # Brief
/// Reject two registrations from the root context and read the statistics.
#[tokio::test]
async fn sdv_rejections_are_counted_in_stats() {
    let (runtime, _activation) = activate(None).await;
    let context = runtime.context();
    for _ in 0..2 {
        let result = context
            .get::<CurrentValueRegistrationService>()
            .unwrap()
            .call(|service, caller| {
                service.register_gauge(caller, MetricId::ObsSubscriberError, &[], noop())
            })
            .unwrap();
        assert!(result.is_err());
    }
    let stats = stats(&runtime);
    assert_eq!(2, stats.rejected_registrations);
    assert_eq!(0, stats.live_registrations);
}

/// Registers a gauge for the first real observable entry and hands the registration to the test.
struct ObservableRegistrar {
    tx: mpsc::Sender<Result<observability_service_contracts::Registration, RegistrationError>>,
}

impl Plugin for ObservableRegistrar {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;
    fn name(&self) -> &str {
        "test.current_values.observable_registrar"
    }
    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none().require::<CurrentValueRegistrationService>()
    }
    async fn apply(&self, context: PluginRunContext, _: &()) -> Result<(), ResourceError> {
        // The memory-monitor session metric is the first observable entry in the registry.
        let callback: observability_service_contracts::CurrentValueCallback = Arc::new(
            |observer: &mut dyn observability_service_contracts::ValueObserver| {
                observer
                    .observe(observability_service_contracts::CurrentValue::U64(3), &[])
                    .map_err(Into::into)
            },
        );
        let outcome = context
            .get::<CurrentValueRegistrationService>()
            .and_then(|service| {
                service.call(|service, caller| {
                    service.register_gauge(
                        caller,
                        MetricId::CodeagentProcessSessionsActive,
                        &[],
                        callback,
                    )
                })
            });
        let result = match outcome {
            Ok(inner) => inner,
            Err(error) => panic!("service call failed: {error}"),
        };
        let _ = self.tx.send(result);
        Ok(())
    }
}

/// SDV for the first real observable entry
/// # Brief
/// Register a gauge for the memory-monitor session metric from a mounted plugin, collect once,
/// unload the plugin and collect again.
#[tokio::test]
async fn sdv_observable_gauge_registers_exports_and_revokes() {
    let fixture = MeterFixture::new();
    let (runtime, _activation) = activate(Some(fixture.meter())).await;
    let (tx, rx) = mpsc::channel();
    let handle = runtime
        .context()
        .plugin(ObservableRegistrar { tx }, ())
        .await
        .unwrap();
    let registration = rx.recv().unwrap().expect("registration is accepted");
    let (unit, exported) =
        support::meter::points(&fixture.collect(), "codeagent.process.sessions.active");
    assert_eq!("{session}", unit);
    assert_eq!(
        vec![(3.0, Vec::<(String, String)>::new())],
        exported
            .into_iter()
            .map(|point| (point.value, point.attributes))
            .collect::<Vec<_>>()
    );
    handle.dispose().await.unwrap();
    assert!(!registration.is_active());
    let exported =
        support::meter::points(&fixture.collect(), "codeagent.process.sessions.active").1;
    assert!(exported.is_empty());
    assert_eq!(0, stats(&runtime).live_registrations);
}
