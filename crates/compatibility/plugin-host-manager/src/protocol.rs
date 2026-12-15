//! 边界协议的类型。线上消息的类型来自边界契约（`external_wire::boundary`，即 CodeAgentContracts 的
//! `boundary-wire`）；这里只定义内核内部的错误、状态与快照。

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub use external_wire::boundary::{
    AbortRequest, AbortScope, AdapterDeclaration, AdapterStatus, AdapterStatusKind,
    CapabilityReport, CommandDeclaration, DecisionKind, EventAck, EventNotify, EventTruncated,
    GrantKind, HookContext, HookDecision, HookDeclaration, HookFrame, HookGrant, HookInvokeRequest,
    HookInvokeResponse, HookMode, HookPatch, HookPhase, InitializeParams, InitializeResult,
    IsolationInfo, JsonRpcError, JsonRpcFrame, MAX_FRAME_BYTES, ManifestReport, OutcomeKind,
    PROTOCOL_VERSION, PatchOp, PluginLoadRequest, PluginLoadResponse, PluginOutcome,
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
    pub json_rpc: Option<JsonRpcError>,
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

    pub fn json_rpc(&mut self) -> JsonRpcError {
        self.json_rpc
            .get_or_insert_with(|| JsonRpcError {
                code: stale_code(self.kind),
                message: stale_message(self.kind).to_owned(),
                data: external_wire::boundary::JsonRpcErrorData {
                    code: stale_reason(self.kind).to_owned(),
                    limit_bytes: None,
                    read_bytes: None,
                    extra: serde_json::Map::new(),
                },
            })
            .clone()
    }
}

fn stale_code(kind: SidecarErrorKind) -> i32 {
    match kind {
        SidecarErrorKind::InvalidRequest => wire::INVALID_PARAMS,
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
        SidecarErrorKind::NodeUnavailable => "node unavailable",
        SidecarErrorKind::TransportUnavailable => "transport unavailable",
        SidecarErrorKind::HandshakeTimeout | SidecarErrorKind::RequestTimeout => "stale",
        SidecarErrorKind::WorkerGone | SidecarErrorKind::Internal => "stale",
    }
}

fn stale_reason(kind: SidecarErrorKind) -> &'static str {
    match kind {
        SidecarErrorKind::HandshakeTimeout | SidecarErrorKind::RequestTimeout => "frame.stale",
        SidecarErrorKind::ProtocolMismatch => "unit.protocol_mismatch",
        SidecarErrorKind::MethodMissing => "unit.method_missing",
        _ => "worker.gone",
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

/// 首版放行的 SDK 反向调用方法；内核按单元复核，不在表里的 `service/call` 拒绝。
pub const SDK_METHODS: [&str; 4] = ["promptAsync", "session.fork", "create", "abort"];

pub fn sdk_whitelist() -> BTreeSet<&'static str> {
    SDK_METHODS.into_iter().collect()
}
