//! Worker/WASM Host 共享的请求、响应、状态和资源模型。

use serde::{Deserialize, Serialize};

/// 插件启动时必须回传的一次性连接身份。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HandshakeRequest {
    pub request_id: String,
    pub launch_nonce: String,
    pub plugin_id: String,
    pub plugin_version: String,
    pub host_api_range: String,
    pub protocol_version: String,
    pub capability_digest: String,
}

/// Host 对握手请求的确认结果。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct HandshakeResponse {
    pub request_id: String,
    pub accepted: bool,
    pub host_protocol_version: String,
    pub capabilities: Vec<String>,
}

/// 执行一次插件能力调用的统一请求。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct InvokeRequest {
    pub request_id: String,
    pub trace_id: String,
    pub capability: String,
    pub input: String,
    pub deadline_ms: u64,
    pub idempotency_key: String,
}

/// 调用是否产生了可确认的外部副作用。
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum SideEffectState {
    None,
    IntentRecorded,
    Completed,
    OutcomeUnknown,
}

/// Host 返回的调用结果。`OutcomeUnknown` 禁止上层直接重放副作用。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct InvokeResponse {
    pub request_id: String,
    pub status: InvokeStatus,
    pub output: Option<String>,
    pub side_effect_state: SideEffectState,
    pub usage: Usage,
}

/// 传输层只发送新接纳的调用。重复请求复用活动租约。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InvocationAdmission {
    New(InvokeResponse),
    Existing(InvokeResponse),
}

impl InvocationAdmission {
    #[doc(hidden)]
    pub fn into_response(self) -> InvokeResponse {
        match self {
            Self::New(response) | Self::Existing(response) => response,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum InvokeStatus {
    Accepted,
    Completed,
    Cancelled,
    ResourceExhausted,
    Failed,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct Usage {
    pub fuel: u64,
    pub wall_time_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CancelRequest {
    pub request_id: String,
    pub target_request_id: String,
    pub reason: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct HealthResponse {
    pub status: HealthStatus,
    pub active_invocations: usize,
    pub detail: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum HealthStatus {
    Starting,
    Healthy,
    Degraded,
    Unhealthy,
    Draining,
    Stopped,
}

/// 本机监督器提供的探测结果，独立于控制器的生命周期。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProbeOutcome {
    Healthy,
    Degraded,
    Unhealthy,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InterruptionReason {
    InvocationDeadline,
    DrainDeadline,
    ForcedShutdown,
    WorkerFailed,
}

/// 被 Host 中止且尚无确认结果的调用，交由应用层更新调用账本。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InterruptedInvocation {
    pub request_id: String,
    pub idempotency_key: String,
    pub reason: InterruptionReason,
    pub side_effect_state: SideEffectState,
}

/// 关闭命令当前的排空状态及需要对账的调用。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShutdownReport {
    pub state: HostState,
    pub active_invocations: usize,
    pub interrupted: Vec<InterruptedInvocation>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ShutdownRequest {
    pub request_id: String,
    pub deadline_ms: u64,
    pub force: bool,
}

/// Host 可观测的生命周期状态。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostState {
    AwaitingHandshake,
    Ready,
    Degraded,
    Draining,
    Stopped,
    Failed,
}

/// 单次调用的资源限制。Host 在转发调用前先执行预算检查。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResourceLimits {
    pub max_concurrency: usize,
    pub max_fuel: u64,
    pub max_deadline_ms: u64,
}
