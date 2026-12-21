//! 安装结构化日志和可选 OTLP 导出。遥测只接收专用埋点的固定字段。

use axum::http::StatusCode;
use opentelemetry::{
    KeyValue,
    metrics::{Counter, Histogram, Meter, MeterProvider},
    trace::TraceContextExt,
};
use std::{env, io, path::Path, sync::OnceLock, time::Duration};
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::{
    Layer,
    filter::{LevelFilter, filter_fn},
    fmt::writer::EitherWriter,
    layer::SubscriberExt,
    util::SubscriberInitExt,
};

pub(crate) mod component;
mod context_log;
mod startup;
pub use startup::Startup;
mod config;
pub(crate) mod event_connections;
mod model_log;
mod provider_metrics;
mod providers;
pub(crate) mod storage_metrics;
pub(crate) mod tool_metrics;
pub(crate) mod turn_metrics;

mod core_log;
use providers::Providers;

const TARGET: &str = "codeagent_observability";
pub(crate) const LOCAL_PLUGIN_TARGET: &str = "codeagent_builtin_plugins";
pub(crate) const LOCAL_SECURITY_TARGET: &str = "codeagent_security";
pub(crate) const LOCAL_EXTENSION_SIDECAR_TARGET: &str = "codeagent_extension_sidecar";
pub(crate) use codeagent_plugin_runtime_diagnostics::worker_dependencies::LOCAL_WORKER_DEPENDENCY_TARGET;
pub(crate) const LOCAL_WASI_DEPENDENCY_TARGET: &str = "codeagent_wasi_dependencies";
static HTTP: OnceLock<HttpMetrics> = OnceLock::new();
static EXPORT_METER: OnceLock<Meter> = OnceLock::new();

/// bootstrap 的导出 Meter；OTLP 未启用时为 `None`。供经它导出指标的组件在装配时取用。
pub(crate) fn export_meter() -> Option<Meter> {
    EXPORT_METER.get().cloned()
}

fn publish_export_meter(meter: &Meter) {
    let _ = EXPORT_METER.set(meter.clone());
}

struct HttpMetrics {
    requests: Counter<u64>,
    duration: Histogram<f64>,
}

/// 观测性初始化句柄：持有 OTLP provider 与本机日志层的 flush 守卫，析构时按序收尾。
#[must_use]
pub struct Observability {
    providers: Option<Providers>,
    /// 异步文件日志的 flush 守卫，必须活到进程退出。
    _file_log_guard: Option<tracing_appender::non_blocking::WorkerGuard>,
}

impl Observability {
    /// 保留 CLI 的 stderr 诊断；未提供服务数据目录时沿用工作目录下的 `logs/`。
    pub fn initialize() -> Self {
        match core_log::writer(Path::new("logs")) {
            Ok(file) => Self::install(Some(file), true),
            Err(_) => {
                let observability = Self::install(None, true);
                tracing::warn!(target: TARGET, "core_log_file_unavailable");
                observability
            }
        }
    }

    /// Keep Core tracing diagnostics off the terminal inherited by the UI.
    pub fn for_terminal(data_dir: &Path) -> io::Result<Self> {
        let file = core_log::writer(&data_dir.join("logs"))?;
        Ok(Self::install(Some(file), false))
    }

    fn install(
        file: Option<(
            tracing_appender::non_blocking::NonBlocking,
            tracing_appender::non_blocking::WorkerGuard,
        )>,
        stderr: bool,
    ) -> Self {
        let (providers, rejected) = match config::configure(|key| env::var(key), Providers::new) {
            Ok(Some(Some(providers))) => (Some(providers), false),
            Ok(None) => (None, false),
            Ok(Some(None)) | Err(_) => (None, true),
        };
        let (writer, guard) = file.unzip();
        let initialized = subscriber(
            providers.as_ref(),
            move || match writer.as_ref() {
                Some(writer) => EitherWriter::A(writer.clone()),
                None => EitherWriter::B(io::sink()),
            },
            stderr.then_some(io::stderr),
            local_diagnostic_level(),
        )
        .try_init()
        .is_ok();
        if !initialized {
            return Self {
                providers,
                _file_log_guard: None,
            };
        }
        if let Some(providers) = &providers {
            let _ = agent_observation::install(providers.trace.clone());
            opentelemetry::global::set_meter_provider(providers.metrics.clone());
            let meter = providers.metrics.meter("codeagent");
            publish_export_meter(&meter);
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
        Self {
            providers,
            _file_log_guard: guard,
        }
    }

    pub fn ready(&self) {
        tracing::info!(target: TARGET, "service_listening");
    }
}

/// 组合统一文件输出、可选 CLI stderr 诊断与 OTLP。模型摘要使用同一 writer，
/// 但由专用 formatter 输出，两个文件层的事件集合互斥。
fn subscriber<L, S>(
    providers: Option<&Providers>,
    local_writer: L,
    stderr_writer: Option<S>,
    stderr_level: LevelFilter,
) -> impl tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a> + use<L, S>
where
    L: for<'a> tracing_subscriber::fmt::MakeWriter<'a> + Clone + Send + Sync + 'static,
    S: for<'a> tracing_subscriber::fmt::MakeWriter<'a> + Send + Sync + 'static,
{
    let model_writer = local_writer.clone();
    let subscriber = tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .json()
                .event_format(context_log::ContextJson)
                .with_writer(local_writer)
                .with_filter(filter_fn(is_application_log)),
        )
        .with(
            tracing_subscriber::fmt::layer()
                .event_format(model_log::ModelLogFormat)
                .with_writer(model_writer)
                .with_filter(filter_fn(is_model_log)),
        )
        .with(stderr_writer.map(|writer| {
            tracing_subscriber::fmt::layer()
                .json()
                .with_writer(writer)
                .with_filter(stderr_level)
                .with_filter(filter_fn(is_local_diagnostic))
        }));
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
                .with_filter(filter_fn(|metadata| {
                    matches!(
                        metadata.target(),
                        TARGET | codeagent_plugin_http_server::LOG_TARGET
                    )
                }))
        }))
}

/// 本机诊断写入标准错误的最低级别。
///
/// SDK 启动器拉起的服务，标准错误会被客户端原样转发到客户端自己的终端。启动器没有要求调试输出时，
/// 这里只输出警告及以上级别，避免模型请求之类的常规日志刷进客户端界面；其他启动方式保持信息级别。
fn local_diagnostic_level() -> LevelFilter {
    let launched_by_sdk = env::var_os("CODEAGENT3_LAUNCHER_PID").is_some();
    let debug_requested = env::var_os("CODEAGENT3_DEFAULT_DEBUG").is_some();
    if launched_by_sdk && !debug_requested {
        LevelFilter::WARN
    } else {
        LevelFilter::INFO
    }
}

/// 判断事件是否属于本机诊断：宿主自有诊断，以及已在白名单内的插件诊断。
fn is_local_diagnostic(metadata: &tracing::Metadata<'_>) -> bool {
    matches!(
        metadata.target(),
        TARGET
            | "agent_observation"
            | codeagent_plugin_http_server::LOG_TARGET
            | LOCAL_PLUGIN_TARGET
            | LOCAL_SECURITY_TARGET
            | LOCAL_EXTENSION_SIDECAR_TARGET
            | LOCAL_WORKER_DEPENDENCY_TARGET
            | LOCAL_WASI_DEPENDENCY_TARGET
            | codeagent_plugin_otel_telemetry::LOG_TARGET
            | codeagent_plugin_cac_llm::HTTPS_MODEL_REQUEST_TARGET
            | codeagent_plugin_permission::LOG_TARGET
            | codeagent_plugin_permission_approval::LOG_TARGET
            | codeagent_plugin_workspace_management::LOG_TARGET
            | codeagent_plugin_sandbox_isolation::LOG_TARGET
            | codeagent_plugin_session_management::codeagent::context_attachments::LOG_TARGET
            | codeagent_plugin_execution_plans::LOG_TARGET
            | codeagent_plugin_subagent::LOG_TARGET
            | codeagent_plugin_agent_team::LOG_TARGET
            | agent_task_jobs_adapter::LOG_TARGET
            | AGENT_RUNTIME_LOG_TARGET
            | codeagent_plugin_tool_runtime::LOG_TARGET
            | codeagent_plugin_language_service::LOG_TARGET
            | LOCAL_BACKGROUND_JOBS_TARGET
    )
}

/// 后台任务诊断事件的日志 target。
pub(crate) const LOCAL_BACKGROUND_JOBS_TARGET: &str = "codeagent_background_jobs";

/// Agent Runtime 诊断事件的日志 target。
pub(crate) const AGENT_RUNTIME_LOG_TARGET: &str = "codeagent_agent_runtime";

fn is_model_log(metadata: &tracing::Metadata<'_>) -> bool {
    metadata.target() == codeagent_plugin_cac_llm::MODEL_API_CALL_LOG_TARGET
}

fn is_application_log(metadata: &tracing::Metadata<'_>) -> bool {
    if is_model_log(metadata) {
        return false;
    }
    if metadata.target() == codeagent_plugin_http_server::LOG_TARGET {
        // 不落盘每条路由的 DEBUG 装卸事件；保留低级别的固定字段故障诊断。
        return *metadata.level() <= tracing::Level::INFO
            || metadata.fields().field("error.type").is_some();
    }
    (*metadata.level() <= tracing::Level::INFO && is_local_diagnostic(metadata))
        || is_agent_runtime_log(metadata)
        || is_context_management_log(metadata)
}

fn is_agent_runtime_log(metadata: &tracing::Metadata<'_>) -> bool {
    matches!(
        metadata.target(),
        crate::observability::AGENT_RUNTIME_LOG_TARGET
            | codeagent_plugin_tool_runtime::LOG_TARGET
            | codeagent_plugin_permission::LOG_TARGET
            | codeagent_plugin_permission_approval::LOG_TARGET
            | codeagent_plugin_subagent::LOG_TARGET
            | codeagent_plugin_agent_team::LOG_TARGET
            | agent_task_jobs_adapter::LOG_TARGET
            | LOCAL_BACKGROUND_JOBS_TARGET
    )
}

/// context-management 日志保持原文件过滤范围，不进入 CLI stderr 白名单。
fn is_context_management_log(metadata: &tracing::Metadata<'_>) -> bool {
    const PREFIXES: [&str; 6] = [
        "codeagent_session", // session-management: session / session_meta / session_meta_title …
        "codeagent_compact", // session-management: compact / compact_auto / compact_llm
        "codeagent_context", // session-management: context / context_prompt / context_token_meter / context_attachments
        "codeagent_transcript", // session-management: transcript / transcript_jsonl
        "codeagent_storage", // session-management: storage
        "codeagent_memory", // memory-management: memory_auto_workspace / memory_dream / memory_experience / memory_eliminate …
    ];
    PREFIXES
        .iter()
        .any(|prefix| metadata.target().starts_with(prefix))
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

#[cfg(test)]
#[path = "../tests/unit/observability/memory_logs.rs"]
mod memory_logs;
