//! 安装结构化日志和可选 OTLP 导出。遥测只接收专用埋点的固定字段。

use axum::http::StatusCode;
use configuration_and_feature_flags_contracts::services::feature_flags::FeatureFlagSdk;
use opentelemetry::{
    KeyValue,
    metrics::{Counter, Histogram, MeterProvider},
    trace::TraceContextExt,
};
use std::{
    env,
    sync::{Arc, OnceLock},
    time::Duration,
};
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::{Layer, filter::filter_fn, layer::SubscriberExt, util::SubscriberInitExt};

pub(crate) mod component;
mod config;
pub(crate) mod event_connections;
mod provider_metrics;
mod providers;
pub(crate) mod storage_metrics;
pub(crate) mod tool_metrics;
pub(crate) mod turn_metrics;
use providers::Providers;

const TARGET: &str = "codeagent_observability";
const DISABLE_TRAFFIC: &str = "DISABLE_NONESSENTIAL_TRAFFIC";
pub(crate) const LOCAL_SECURITY_TARGET: &str = "codeagent_security";
pub(crate) const LOCAL_WORKER_DEPENDENCY_TARGET: &str = "codeagent_worker_dependencies";
pub(crate) const LOCAL_WASI_DEPENDENCY_TARGET: &str = "codeagent_wasi_dependencies";
static HTTP: OnceLock<HttpMetrics> = OnceLock::new();

struct HttpMetrics {
    requests: Counter<u64>,
    duration: Histogram<f64>,
}

#[derive(Default)]
pub(super) struct TrafficGate {
    flags: OnceLock<Arc<FeatureFlagSdk>>,
    disabled_without_service: bool,
    frozen: OnceLock<bool>,
}

impl TrafficGate {
    fn new() -> Self {
        Self {
            // Wait for the Core decision before sending startup telemetry.
            disabled_without_service: true,
            ..Self::default()
        }
    }

    pub(super) fn disabled(&self) -> bool {
        if let Some(&disabled) = self.frozen.get() {
            return disabled;
        }
        let disabled = self
            .flags
            .get()
            .and_then(|flags| flags.try_eval_feature(DISABLE_TRAFFIC))
            .map_or(self.disabled_without_service, |evaluation| {
                evaluation.into_value_or(false)
            });
        self.frozen.get().copied().unwrap_or(disabled)
    }

    pub(super) fn freeze(&self) {
        self.frozen.get_or_init(|| self.disabled());
    }
}

#[must_use]
pub struct Observability {
    providers: Option<Providers>,
    traffic: Arc<TrafficGate>,
}

impl Observability {
    /// 在 Tokio 运行时内初始化一次，默认只写本机 JSON 日志。
    pub fn initialize() -> Self {
        let traffic = Arc::new(TrafficGate::new());
        let (providers, rejected) = match config::configure(
            |key| env::var(key),
            |config| Providers::new(config, traffic.clone()),
        ) {
            Ok(Some(Some(providers))) => (Some(providers), false),
            Ok(None) => (None, false),
            Ok(Some(None)) | Err(_) => (None, true),
        };
        let initialized = subscriber(providers.as_ref(), std::io::stderr)
            .try_init()
            .is_ok();
        if !initialized {
            return Self { providers, traffic };
        }
        if let Some(providers) = &providers {
            opentelemetry::global::set_meter_provider(providers.metrics.clone());
            let meter = providers.metrics.meter("codeagent");
            event_connections::install(&meter);
            provider_metrics::install(&meter);
            storage_metrics::install(&meter);
            tool_metrics::install(&meter);
            turn_metrics::install(&meter);
            let _ = HTTP.set(HttpMetrics {
                requests: meter.u64_counter("codeagent.http.requests").build(),
                duration: meter
                    .f64_histogram("codeagent.http.duration")
                    .with_unit("s")
                    .build(),
            });
        }
        if rejected {
            tracing::warn!(target: TARGET, "otlp_configuration_rejected");
        }
        tracing::info!(target: TARGET, export_enabled = providers.is_some(), "service_starting");
        Self { providers, traffic }
    }

    pub(crate) fn bind_feature_flags(&self, service: &mut crate::LocalService) {
        if self.providers.is_some()
            && let Some(flags) = service.feature_flags()
            && self.traffic.flags.set(flags).is_ok()
        {
            service.bind_telemetry_traffic(self.traffic.clone());
        }
    }

    pub fn ready(&self) {
        tracing::info!(target: TARGET, "service_listening");
    }
}

fn subscriber<W>(providers: Option<&Providers>, writer: W) -> impl tracing::Subscriber + use<W>
where
    W: for<'a> tracing_subscriber::fmt::MakeWriter<'a> + Send + Sync + 'static,
{
    let subscriber = tracing_subscriber::registry().with(
        tracing_subscriber::fmt::layer()
            .json()
            .with_writer(writer)
            .with_filter(filter_fn(|metadata| {
                matches!(
                    metadata.target(),
                    TARGET
                        | LOCAL_SECURITY_TARGET
                        | LOCAL_WORKER_DEPENDENCY_TARGET
                        | LOCAL_WASI_DEPENDENCY_TARGET
                        | codeagent_plugin_configuration_and_feature_flags::feature_flags::LOG_TARGET
                        | codeagent_plugin_model_providers::HTTPS_MODEL_REQUEST_TARGET
                )
            })),
    );
    subscriber
        .with(providers.map(|providers| {
            tracing_opentelemetry::layer()
                .with_tracer(providers.tracer())
                .with_location(false)
                .with_threads(false)
                .with_filter(filter_fn(|metadata| metadata.target() == TARGET))
        }))
        .with(providers.map(|providers| {
            opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge::new(&providers.logs)
                .with_filter(filter_fn(|metadata| metadata.target() == TARGET))
        }))
}

impl Drop for Observability {
    fn drop(&mut self) {
        tracing::info!(target: TARGET, "service_stopped");
        if let Some(providers) = self.providers.take() {
            providers.shutdown();
        }
    }
}

pub(crate) fn turn_span(resuming_approval: bool) -> tracing::Span {
    tracing::info_span!(
        target: TARGET,
        parent: None,
        "turn.run",
        resuming_approval,
        retry_provider = tracing::field::Empty,
        outcome = tracing::field::Empty
    )
}

pub(crate) fn trace_id(span: &tracing::Span) -> Option<String> {
    let context = span.context();
    let span = context.span();
    let identity = span.span_context();
    identity.is_valid().then(|| identity.trace_id().to_string())
}

pub(crate) fn record_http(status: StatusCode, elapsed: Duration) {
    if let Some(metrics) = HTTP.get() {
        let attributes = [KeyValue::new(
            "http.response.status_code",
            i64::from(status.as_u16()),
        )];
        metrics.requests.add(1, &attributes);
        metrics.duration.record(elapsed.as_secs_f64(), &attributes);
    }
}

#[cfg(test)]
#[path = "../tests/unit/observability/tests.rs"]
mod tests;
