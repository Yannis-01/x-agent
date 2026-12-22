//! 请求作用域内的协议观测数据。只携带日志需要的标识、计数和时间。

mod http_attempt;
pub use http_attempt::{HttpAttemptStage, ModelHttpAttempt, strip_model_trace_headers};

use core_contracts::{ModelFailure, ModelFailureDetail};
use std::{
    future::Future,
    sync::{Arc, Mutex},
    time::Instant,
};

/// 模型请求摘要和流式等待告警使用同一个日志目标。
pub const MODEL_API_CALL_LOG_TARGET: &str = "codeagent_model_management";

/// 最近一次请求尝试在协议层记录的观测数据。
#[derive(Clone, Default)]
pub struct WireObservation {
    /// 发给服务端的实际模型 ID。
    pub model: Option<String>,
    /// 请求是否使用流式响应。
    pub streaming: Option<bool>,
    /// 请求中的思考模式开关。未指定时为 `None`。
    pub enable_thinking: Option<bool>,
    /// 首次观测到流式响应内容的时刻，用于计算首 token 延迟。
    pub first_token: Option<Instant>,
    /// 协议层记录的模型停止原因。
    pub stop_reason: Option<&'static str>,
    /// 服务端报告的缓存写入 token 数。
    pub cache_create: Option<u64>,
    pub diagnostics: AttemptDiagnostics,
}

/// Bounded diagnostic fields for the last attempt. Never retain error text or frames.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct AttemptDiagnostics {
    pub http_status: Option<u16>,
    pub failure_stage: Option<&'static str>,
    pub io_error_kind: Option<&'static str>,
    pub sse_frames: Option<u64>,
    pub last_frame: Option<Instant>,
    pub terminal_received: Option<bool>,
}

#[derive(Clone, Copy)]
pub enum Truncation {
    MissingTerminal,
    MissingFinishReason,
    MissingUsage,
    MissingBody,
    InternalStream,
}

impl Truncation {
    pub fn failure(self) -> ModelFailure {
        use core_contracts::{ModelFailureCause as Cause, ModelFailureStage as Stage};
        let (label, cause) = match self {
            Self::MissingTerminal => ("missing_sse_terminal", Cause::MissingSseTerminal),
            Self::MissingFinishReason => ("missing_finish_reason", Cause::MissingFinishReason),
            Self::MissingUsage => ("missing_usage", Cause::MissingUsage),
            Self::MissingBody => ("missing_body", Cause::MissingBody),
            Self::InternalStream => ("internal_stream", Cause::InternalStreamEnded),
        };
        record(|wire| {
            wire.diagnostics.failure_stage.get_or_insert(label);
        });
        let stage = if matches!(self, Self::InternalStream) {
            Stage::InternalStream
        } else {
            Stage::Decode
        };
        ModelFailure::from_detail(ModelFailureDetail::Truncated).with_diagnostics(
            core_contracts::ModelFailureDiagnostics {
                stage: Some(stage),
                cause: Some(cause),
                ..Default::default()
            },
        )
    }
}

/// Raw hook retries can bypass the codec's request encoder.
pub fn reset_attempt_diagnostics() {
    record(|wire| wire.diagnostics = AttemptDiagnostics::default());
}

pub fn record_response(status: u16, streaming: bool) {
    record(|wire| {
        let diagnostics = &mut wire.diagnostics;
        diagnostics.http_status = Some(status);
        if streaming && (200..300).contains(&status) {
            diagnostics.sse_frames = Some(0);
            diagnostics.terminal_received = Some(false);
        }
    });
}

pub fn record_terminal() {
    record(|wire| wire.diagnostics.terminal_received = Some(true));
}

pub fn record_send_error(error: &(dyn std::error::Error + 'static)) {
    record_io_error("send", error);
}

pub(crate) fn record_io_error(stage: &'static str, error: &(dyn std::error::Error + 'static)) {
    let kind = io_kind(error);
    record(|wire| {
        let diagnostics = &mut wire.diagnostics;
        if diagnostics.failure_stage.is_none() {
            diagnostics.failure_stage = Some(stage);
            diagnostics.io_error_kind = kind;
        }
    });
}

/// Carry only classified facts across the transport/codec boundary.
pub fn io_diagnostics(
    stage: core_contracts::ModelFailureStage,
    error: &(dyn std::error::Error + 'static),
) -> core_contracts::ModelFailureDiagnostics {
    use core_contracts::{ModelFailureCause as Cause, ModelFailureStage as Stage};
    let cause = match io_kind(error) {
        Some("connection_reset") => Some(Cause::ConnectionReset),
        Some("connection_refused") => Some(Cause::ConnectionRefused),
        Some("connection_aborted") => Some(Cause::ConnectionAborted),
        Some("broken_pipe") => Some(Cause::BrokenPipe),
        Some("tls_missing_close_notify") => Some(Cause::TlsMissingCloseNotify),
        Some("unexpected_eof") => Some(Cause::UnexpectedEof),
        _ if stage == Stage::ResponseBody => Some(Cause::BodyReadFailed),
        _ => None,
    };
    core_contracts::ModelFailureDiagnostics {
        stage: Some(stage),
        cause,
        ..Default::default()
    }
}

// io::Error::source skips the wrapped cause. Walk it explicitly and bound the
// traversal for arbitrary body implementations.
fn io_kind(mut error: &(dyn std::error::Error + 'static)) -> Option<&'static str> {
    use std::io::{Error, ErrorKind};
    let mut fallback = None;
    for _ in 0..16 {
        let next = if let Some(io) = error.downcast_ref::<Error>() {
            match io.kind() {
                ErrorKind::ConnectionReset => return Some("connection_reset"),
                ErrorKind::ConnectionRefused => return Some("connection_refused"),
                ErrorKind::ConnectionAborted => return Some("connection_aborted"),
                ErrorKind::BrokenPipe => return Some("broken_pipe"),
                ErrorKind::TimedOut => return Some("timed_out"),
                ErrorKind::UnexpectedEof => {
                    // rustls 0.23 exposes a missing close_notify only as an io::Error.
                    // A generic EOF alone cannot identify a TLS failure.
                    if io.get_ref().is_some_and(|inner| {
                        inner
                            .to_string()
                            .starts_with("peer closed connection without sending TLS close_notify:")
                    }) {
                        return Some("tls_missing_close_notify");
                    }
                    fallback = Some("unexpected_eof");
                }
                _ => {
                    fallback.get_or_insert("other");
                }
            }
            io.get_ref()
                .map(|inner| inner as &(dyn std::error::Error + 'static))
        } else {
            error.source()
        };
        let Some(inner) = next else { break };
        error = inner;
    }
    fallback
}

/// 将请求作用域内的协议观测数据汇集到同一份快照。
#[derive(Clone, Default)]
pub struct ObserveWire(Arc<Mutex<WireObservation>>);

tokio::task_local! {
    static MODEL_WIRE: ObserveWire;
}

impl ObserveWire {
    /// 在轮询 `future` 时，将协议层的观测数据写入此记录器。
    pub async fn scope<F: Future>(&self, future: F) -> F::Output {
        MODEL_WIRE.scope(self.clone(), future).await
    }

    /// 复制当前请求的观测数据。
    pub fn snapshot(&self) -> WireObservation {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
}

fn record(update: impl FnOnce(&mut WireObservation)) {
    let _ = MODEL_WIRE.try_with(|wire| {
        update(&mut wire.0.lock().unwrap_or_else(|error| error.into_inner()));
    });
}

/// Diagnostic labels only: short model slugs, optionally namespaced (org/model).
pub fn diagnostic_id(id: &str) -> &str {
    use {regex::Regex, std::sync::LazyLock};
    static SLUG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[A-Za-z0-9](?:[A-Za-z0-9_-]|\.[0-9])*$").expect("valid model slug")
    });
    let valid = |s: &str| {
        SLUG.is_match(s)
            && s.parse::<std::net::Ipv4Addr>().is_err()
            && !s.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("sk-"))
    };
    if id.len() <= 96 && id.splitn(2, '/').all(valid) {
        id
    } else {
        "[redacted]"
    }
}

/// 记录新一次请求尝试的模型 ID、流式模式和思考开关，并重置上一尝试的观测数据。
pub fn record_model_request(model: &str, streaming: bool, enable_thinking: Option<bool>) {
    record(|wire| {
        *wire = WireObservation {
            model: Some(model.to_owned()),
            streaming: Some(streaming),
            enable_thinking,
            ..Default::default()
        };
    });
}

/// 记录首次观测到流式响应内容的时刻，后续观测保留首次记录。
pub fn record_first_model_token() {
    record(|wire| {
        wire.first_token.get_or_insert_with(Instant::now);
    });
}

pub(crate) fn record_sse_frame(first_content: bool) {
    record(|wire| {
        let now = Instant::now();
        let diagnostics = &mut wire.diagnostics;
        diagnostics.sse_frames = Some(diagnostics.sse_frames.unwrap_or_default().saturating_add(1));
        diagnostics.last_frame = Some(now);
        if first_content {
            wire.first_token.get_or_insert(now);
        }
    });
}

/// 记录当前请求在协议层观测到的模型停止原因。
pub fn record_model_stop(reason: &'static str) {
    record(|wire| wire.stop_reason = Some(reason));
}

/// 记录服务端报告的缓存写入 token 数，未报告时传入 `None`。
pub fn record_model_cache_creation(tokens: Option<u64>) {
    record(|wire| wire.cache_create = tokens);
}
