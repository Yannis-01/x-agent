//! 边界协议的类型。线上消息的类型来自边界契约（`external_wire::boundary`，即 CodeAgentContracts 的
//! `boundary-wire`）；这里只定义内核内部的错误、状态与快照。

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub use external_wire::boundary::{
    AbortRequest, AbortScope, ActiveNotify, ActiveSession, AdapterDeclaration, AdapterStatus,
    AdapterStatusKind, CapabilityReport, CommandDeclaration, DecisionKind, EventAck, EventNotify,
    EventTruncated, GrantKind, HookContext, HookDecision, HookDeclaration, HookFrame, HookGrant,
    HookInvokeRequest, HookInvokeResponse, HookMode, HookPatch, HookPhase, InitializeParams,
    InitializeResult, IsolationInfo, JsonRpcError, JsonRpcFrame, MAX_FRAME_BYTES, ManifestReport,
    OutcomeKind, PROTOCOL_VERSION, PatchOp, PluginLoadRequest, PluginLoadResponse, PluginOutcome,
    PluginUnloadRequest, ServiceCall, ServiceErrorBody, ServiceResult, ToolContext,
    ToolDeclaration, ToolExecuteRequest, ToolExecuteResponse,
};

use external_wire::boundary as wire;

pub const METHOD_INITIALIZE: &str = wire::UNIT_INITIALIZE;
pub const METHOD_PLUGIN_LOAD: &str = wire::PLUGIN_LOAD;
pub const METHOD_PLUGIN_UNLOAD: &str = wire::PLUGIN_UNLOAD;
pub const METHOD_HOOK_INVOKE: &str = wire::HOOK_INVOKE;
pub const METHOD_TOOL_EXECUTE: &str = wire::TOOL_EXECUTE;
pub const METHOD_EVENT_NOTIFY: &str = wire::EVENT_NOTIFY;
pub const METHOD_EVENT_ACK: &str = wire::EVENT_ACK;
pub const METHOD_EVENT_TRUNCATED: &str = wire::EVENT_TRUNCATED;
pub const METHOD_SIGNAL_ABORT: &str = wire::SIGNAL_ABORT;
pub const METHOD_SHUTDOWN: &str = wire::UNIT_SHUTDOWN;
pub const METHOD_MANIFEST: &str = wire::MANIFEST_REPORT;
pub const METHOD_SERVICE_CALL: &str = wire::SERVICE_CALL;
pub const METHOD_SERVICE_RESULT: &str = wire::SERVICE_RESULT;
pub const METHOD_CAPABILITY: &str = wire::REPORT_CAPABILITY;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RestartReason {
    ProcessExit,
    HandshakeTimeout,
    ProtocolError,
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidecarState {
    Stopped,
    Starting,
    Ready,
    /// 空闲退出进行中：新调用等它结束后重新拉起。
    Stopping,
    Restarting,
    Degraded,
}

#[derive(Debug, Clone)]
pub struct SidecarError {
    pub kind: SidecarErrorKind,
    pub detail: Option<String>,
    pub json_rpc: Option<Box<JsonRpcError>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidecarErrorKind {
    NodeUnavailable,
    TransportUnavailable,
    HandshakeTimeout,
    RequestTimeout,
    ProtocolMismatch,
    /// 单元握手时没有声明契约要求的方法。
    MethodMissing,
    AdapterUnsupported,
    InvalidRequest,
    WorkerGone,
    Internal,
}

impl SidecarError {
    pub fn kind(kind: SidecarErrorKind) -> Self {
        Self {
            kind,
            detail: None,
            json_rpc: None,
        }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// 只返回与协议错误码匹配的已登记原因码，忽略对端提供的其他文本。
    pub fn registered_reason(&self) -> Option<&'static str> {
        let rpc = self.json_rpc.as_deref()?;
        let code = rpc.data.code.as_str();
        let allowed: &[&str] = match rpc.code {
            wire::PLUGIN_FAILED => &[wire::REASON_WORKER_START_FAILED, wire::REASON_PLUGIN_FAILED],
            wire::PROTOCOL_MISMATCH => &[wire::REASON_UNIT_PROTOCOL_MISMATCH],
            wire::METHOD_MISSING => &[wire::REASON_UNIT_METHOD_MISSING],
            wire::DENIED => &[
                wire::REASON_UNIT_NOT_READY,
                wire::REASON_BUDGET_INFLIGHT,
                wire::REASON_SERVICE_NOT_OFFERED,
                wire::REASON_GRANT_MISSING,
                wire::REASON_SETTINGS_OUT_OF_SCOPE,
                wire::REASON_SESSION_OUT_OF_SCOPE,
                wire::REASON_BUDGET_NEXT_LIMIT,
                wire::REASON_NEXT_CONCURRENT,
                wire::REASON_BUDGET_NESTING_DEPTH,
                wire::REASON_EVENT_NOT_EMITTABLE,
                wire::REASON_PLUGIN_PROTECTED,
                wire::REASON_ISOLATE_DENIED,
            ],
            wire::STALE => &[
                wire::REASON_OBJECT_STALE,
                wire::REASON_FRAME_STALE,
                wire::REASON_CALL_ABORTED,
                wire::REASON_WORKER_GONE,
                wire::REASON_BUDGET_WALL_CLOCK,
            ],
            wire::CHAIN_ERROR => &[wire::REASON_CHAIN_THROWN],
            wire::INVALID_REQUEST => &[
                wire::REASON_PROTOCOL_INVALID_REQUEST,
                wire::REASON_PROTOCOL_FRAME_TOO_LARGE,
            ],
            wire::METHOD_NOT_FOUND => &[wire::REASON_PROTOCOL_METHOD_NOT_FOUND],
            wire::INVALID_PARAMS => &[
                wire::REASON_PROTOCOL_INVALID_PARAMS,
                wire::REASON_ADAPTER_UNSUPPORTED,
                wire::REASON_UNIT_ALREADY_INITIALIZED,
            ],
            wire::INTERNAL_ERROR => &[wire::REASON_PROTOCOL_INTERNAL, wire::REASON_PROTOCOL_ENCODE],
            wire::PARSE_ERROR => &[wire::REASON_PROTOCOL_PARSE],
            _ => &[],
        };
        allowed.iter().copied().find(|reason| *reason == code)
    }

    pub fn json_rpc(&mut self) -> JsonRpcError {
        self.json_rpc
            .get_or_insert_with(|| {
                Box::new(JsonRpcError {
                    code: stale_code(self.kind),
                    message: stale_message(self.kind).to_owned(),
                    data: wire::JsonRpcErrorData {
                        code: stale_reason(self.kind).to_owned(),
                        limit_bytes: None,
                        read_bytes: None,
                        extra: Default::default(),
                    },
                })
            })
            .as_ref()
            .clone()
    }
}

fn stale_code(kind: SidecarErrorKind) -> i32 {
    match kind {
        SidecarErrorKind::InvalidRequest | SidecarErrorKind::AdapterUnsupported => {
            wire::INVALID_PARAMS
        }
        SidecarErrorKind::ProtocolMismatch => wire::PROTOCOL_MISMATCH,
        SidecarErrorKind::MethodMissing => wire::METHOD_MISSING,
        _ => wire::STALE,
    }
}

fn stale_message(kind: SidecarErrorKind) -> &'static str {
    match kind {
        SidecarErrorKind::InvalidRequest => "invalid_request",
        SidecarErrorKind::ProtocolMismatch => "protocol_mismatch",
        SidecarErrorKind::MethodMissing => "method_missing",
        SidecarErrorKind::AdapterUnsupported => "codeagent 适配器不可用",
        SidecarErrorKind::NodeUnavailable => "node unavailable",
        SidecarErrorKind::TransportUnavailable => "transport unavailable",
        SidecarErrorKind::HandshakeTimeout | SidecarErrorKind::RequestTimeout => "stale",
        SidecarErrorKind::WorkerGone | SidecarErrorKind::Internal => "stale",
    }
}

fn stale_reason(kind: SidecarErrorKind) -> &'static str {
    match kind {
        SidecarErrorKind::HandshakeTimeout | SidecarErrorKind::RequestTimeout => {
            wire::REASON_FRAME_STALE
        }
        SidecarErrorKind::ProtocolMismatch => wire::REASON_UNIT_PROTOCOL_MISMATCH,
        SidecarErrorKind::MethodMissing => wire::REASON_UNIT_METHOD_MISSING,
        SidecarErrorKind::InvalidRequest => wire::REASON_PROTOCOL_INVALID_PARAMS,
        SidecarErrorKind::AdapterUnsupported => wire::REASON_ADAPTER_UNSUPPORTED,
        _ => wire::REASON_WORKER_GONE,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PluginTool {
    pub plugin_id: String,
    pub tool: ToolDeclaration,
}

#[derive(Debug, Clone)]
pub struct SidecarSnapshot {
    pub state: SidecarState,
    pub plugins: Vec<String>,
    pub inflight: usize,
    pub last_event_id: Option<String>,
}

/// 当前放行的 SDK 反向调用方法；内核按单元复核，不在表里的 `service/call` 拒绝。
pub const SDK_METHODS: [&str; 10] = [
    "promptAsync",
    "session.fork",
    "create",
    "abort",
    "session.messages",
    "session.get",
    "command.list",
    "mcp.status",
    "skill.list",
    "server.reload",
];

pub fn sdk_whitelist() -> BTreeSet<&'static str> {
    SDK_METHODS.into_iter().collect()
}
