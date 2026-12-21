//! 安装结构化日志和可选 OTLP 导出。遥测只接收专用埋点的固定字段。

use axum::http::StatusCode;
use opentelemetry::{
    KeyValue,
    metrics::{Counter, Histogram, Meter, MeterProvider},
    trace::TraceContextExt,
};
use std::{env, sync::OnceLock, time::Duration};
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::{
    Layer,
    filter::{LevelFilter, filter_fn},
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
    /// 异步文件日志层的 flush 守卫，必须活到进程退出。
    _file_log_guards: Option<[tracing_appender::non_blocking::WorkerGuard; 5]>,
}

impl Observability {
    /// 在 Tokio 运行时内初始化一次，默认只写本机 JSON 日志。
    pub fn initialize() -> Self {
        Self::with_local_writer(std::io::stderr)
    }

    /// Keep local server diagnostics off the terminal inherited by the UI.
    pub fn for_terminal(data_dir: &std::path::Path) -> std::io::Result<Self> {
        let logs = data_dir.join("logs");
        std::fs::create_dir_all(&logs)?;
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let log = options.open(logs.join("core-stderr.log"))?;
        Ok(Self::with_local_writer(std::sync::Mutex::new(log)))
    }

    fn with_local_writer<L>(local: L) -> Self
    where
        L: for<'a> tracing_subscriber::fmt::MakeWriter<'a> + Send + Sync + 'static,
    {
        let (providers, rejected) = match config::configure(|key| env::var(key), Providers::new) {
            Ok(Some(Some(providers))) => (Some(providers), false),
            Ok(None) => (None, false),
            Ok(Some(None)) | Err(_) => (None, true),
        };
        let (context_management_writer, context_log_guard) =
            buffered_log_writer("./logs", "context-management.log");
        let (model_management_writer, model_log_guard) =
            buffered_log_writer("./logs", "model-management.log");
        let (tool_runtime_writer, tool_runtime_log_guard) =
            buffered_log_writer("./logs", "tool-runtime.log");
        let (subagent_writer, subagent_log_guard) = buffered_log_writer("./logs", "subagent.log");
        let (http_writer, http_guard) = buffered_log_writer("./logs", "http-server.log");
        let initialized = subscriber(
            providers.as_ref(),
            local,
            runtime_log_writer(),
            context_management_writer,
            model_management_writer,
            tool_runtime_writer,
            subagent_writer,
        )
        .with(http_log_layer(http_writer))
        .try_init()
        .is_ok();
        if !initialized {
            return Self {
                providers,
                _file_log_guards: None,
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
            _file_log_guards: Some([
                context_log_guard,
                model_log_guard,
                tool_runtime_log_guard,
                subagent_log_guard,
                http_guard,
            ]),
        }
    }

    pub fn ready(&self) {
        tracing::info!(target: TARGET, "service_listening");
    }
}

/// HTTP 路由注册与卸载使用 DEBUG，文件层独立于终端的级别过滤。
fn http_log_layer<S>(writer: tracing_appender::non_blocking::NonBlocking) -> impl Layer<S>
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
{
    tracing_subscriber::fmt::layer()
        .json()
        .with_writer(writer)
        .with_filter(filter_fn(|metadata| {
            metadata.target() == codeagent_plugin_http_server::LOG_TARGET
        }))
}

/// 组合本机 JSON 日志、各域的文件日志与可选的 OTLP 层。
///
/// writer 由调用方给出，使测试可以用内存验证日志分流。
fn subscriber<L, R, C, M, T, S>(
    providers: Option<&Providers>,
    local_writer: L,
    runtime_log_writer: R,
    context_management_writer: C,
    model_management_writer: M,
    tool_runtime_writer: T,
    subagent_log_writer: S,
) -> impl tracing::Subscriber
+ for<'a> tracing_subscriber::registry::LookupSpan<'a>
+ use<L, R, C, M, T, S>
where
    L: for<'a> tracing_subscriber::fmt::MakeWriter<'a> + Send + Sync + 'static,
    R: for<'a> tracing_subscriber::fmt::MakeWriter<'a> + Send + Sync + 'static,
    C: for<'a> tracing_subscriber::fmt::MakeWriter<'a> + Send + Sync + 'static,
    M: for<'a> tracing_subscriber::fmt::MakeWriter<'a> + Send + Sync + 'static,
    T: for<'a> tracing_subscriber::fmt::MakeWriter<'a> + Send + Sync + 'static,
    S: for<'a> tracing_subscriber::fmt::MakeWriter<'a> + Send + Sync + 'static,
{
    let subscriber = tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .json()
                .event_format(context_log::ContextJson)
                .with_writer(local_writer)
                .with_filter(local_diagnostic_level())
                .with_filter(filter_fn(is_local_diagnostic)),
        )
        .with(
            tracing_subscriber::fmt::layer()
                .json()
                .with_writer(runtime_log_writer)
                .with_filter(filter_fn(is_agent_runtime_log)),
        )
        .with(
            tracing_subscriber::fmt::layer()
                .json()
                .with_writer(context_management_writer)
                .with_filter(filter_fn(is_context_management_log)),
        )
        .with(
            tracing_subscriber::fmt::layer()
                .json()
                .with_writer(subagent_log_writer)
                .with_filter(filter_fn(is_subagent_log)),
        )
        .with(
            tracing_subscriber::fmt::layer()
                .event_format(model_log::ModelLogFormat)
                .with_writer(model_management_writer)
                .with_filter(filter_fn(|metadata| {
                    metadata.target() == codeagent_plugin_cac_llm::MODEL_API_CALL_LOG_TARGET
                })),
        )
        .with(
            tracing_subscriber::fmt::layer()
                .json()
                .with_writer(tool_runtime_writer)
                .with_filter(filter_fn(|metadata| {
                    metadata.target() == codeagent_plugin_tool_runtime::LOG_TARGET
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
///
/// Agent Runtime 一族（Loop、工具运行时、后台任务、协调插件）同时登记为滚动文件的
/// 写入对象；这里再收一份，使联调时能在标准错误上看到同一条日志。子代理模块不在其中：
/// 它的事件只写 `logs/subagent.log`（见 [`is_subagent_log`]）。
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

/// 后台任务诊断事件的日志 target；宿主按它把日志归入 Agent Runtime 的滚动文件。
pub(crate) const LOCAL_BACKGROUND_JOBS_TARGET: &str = "codeagent_background_jobs";

/// 判断事件是否属于 Agent Runtime 的诊断日志。
///
/// Agent Runtime、工具运行时、后台任务与协调插件（团队与装配诊断）由同一次 Loop 驱动，
/// 诊断合并写入同一个滚动文件；它们同时也在本机诊断白名单里，因此同一条日志还会写标准
/// 错误（SDK 终端模式下写 `core-stderr.log`，且按上面的级别规则只留 WARN 及以上）。子代理
/// 模块的事件不走这里：它们按 [`is_subagent_log`] 单独写 `logs/subagent.log`。
/// 工具运行时的诊断在这里保留一份用于串调用链，另按 target 单独写 `logs/tool-runtime.log`。
pub(crate) const AGENT_RUNTIME_LOG_TARGET: &str = "codeagent_agent_runtime";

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

/// 判断事件是否属于子代理模块的诊断日志。
///
/// 子代理模块（派发受理与终态、执行、结果、恢复）的诊断只写工作目录下的
/// `logs/subagent.log`，不进 Agent Runtime 的滚动文件，也不进标准错误：定位子代理问题
/// 时只需要盯这一个文件，按 `agent_id` 就能串起一次派发的受理、终态与全部异常。
fn is_subagent_log(metadata: &tracing::Metadata<'_>) -> bool {
    metadata.target() == codeagent_plugin_subagent::LOG_TARGET
}

/// Agent Runtime 日志文件的写入器：工作目录下 `logs/agent-runtime.log`，按天切分。
fn runtime_log_writer() -> tracing_appender::rolling::RollingFileAppender {
    tracing_appender::rolling::daily("./logs", "agent-runtime.log")
}

/// 判断事件是否属于 context-management 域。
///
/// 该域的日志不进标准错误（SDK 启动器会把 stderr 原样转到客户端界面），
/// 只写 `./logs/context-management.log`。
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

/// 工作目录下 `logs/` 的异步日志写入器，按天切分。
///
/// 返回的 `WorkerGuard` 由 `Observability` 持有到进程退出，保证尾部日志落盘。
fn buffered_log_writer(
    directory: impl AsRef<std::path::Path>,
    filename: &str,
) -> (
    tracing_appender::non_blocking::NonBlocking,
    tracing_appender::non_blocking::WorkerGuard,
) {
    let appender = tracing_appender::rolling::daily(directory, filename);
    // 默认 128k 槽预分配环缓冲空闲即占 ~4MB；收紧到 1024（每通道仅 ~32KB 槽元数据）。
    // 突发日志超出缓冲时按 non_blocking 文档化的有损语义丢行，可接受。
    tracing_appender::non_blocking::NonBlockingBuilder::default()
        .buffered_lines_limit(1024)
        .finish(appender)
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
