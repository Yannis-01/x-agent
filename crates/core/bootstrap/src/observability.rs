//! 安装结构化日志和可选 OTLP 导出。遥测只接收专用埋点的固定字段。

use axum::{extract::Request, middleware::Next, response::Response};
use core_services::base::feature_flags::FeatureFlagSdk;
use opentelemetry::{
    KeyValue,
    metrics::{Counter, Histogram, MeterProvider},
    trace::TraceContextExt,
};
use std::{
    env,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use tracing::Instrument;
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
    disabled: AtomicBool,
}

impl TrafficGate {
    fn new() -> Self {
        let initial =
            codeagent_plugin_configuration_and_feature_flags::feature_flags::process_overrides()
                .get(DISABLE_TRAFFIC)
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
        Self {
            flags: OnceLock::new(),
            disabled: AtomicBool::new(initial),
        }
    }

    pub(super) fn disabled(&self) -> bool {
        if let Some(flags) = self.flags.get()
            && flags.is_active()
        {
            let disabled = flags.get_feature_value(DISABLE_TRAFFIC, false);
            if flags.is_active() {
                self.disabled.store(disabled, Ordering::Relaxed);
                return disabled;
            }
        }
        self.disabled.load(Ordering::Relaxed)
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
        if let Some(flags) = service.feature_flags() {
            // The gate binds once; a later LocalService keeps the first flags instance.
            let _ = self.traffic.flags.set(flags);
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

pub(crate) async fn observe_request(request: Request, next: Next) -> Response {
    let span =
        tracing::info_span!(target: TARGET, "http.request", status_code = tracing::field::Empty);
    let started = Instant::now();
    // 只采集状态和耗时。URI、业务 ID、头部和请求或响应正文均不进入遥测。
    async move {
        let response = next.run(request).await;
        let status = response.status();
        let code = status.as_u16();
        tracing::Span::current().record("status_code", code);
        if status.is_server_error() {
            tracing::warn!(target: TARGET, status_code = code, "http_request_failed");
        }
        if let Some(metrics) = HTTP.get() {
            let attributes = [KeyValue::new("http.response.status_code", i64::from(code))];
            metrics.requests.add(1, &attributes);
            metrics
                .duration
                .record(started.elapsed().as_secs_f64(), &attributes);
        }
        response
    }
    .instrument(span)
    .await
}

#[cfg(test)]
#[path = "../tests/unit/observability/tests.rs"]
mod tests;
