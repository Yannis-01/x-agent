//! Standard CodeAgent extension sidecar protocol DTOs.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::PathBuf;

pub const PROTOCOL_VERSION: &str = "0.2";
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
pub const SDK_METHODS: [&str; 4] = ["promptAsync", "session.fork", "create", "abort"];

pub const METHOD_INITIALIZE: &str = "unit/initialize";
pub const METHOD_PLUGIN_LOAD: &str = "plugin/load";
pub const METHOD_PLUGIN_UNLOAD: &str = "plugin/unload";
pub const METHOD_HOOK_INVOKE: &str = "hook/invoke";
pub const METHOD_TOOL_EXECUTE: &str = "tool/execute";
pub const METHOD_EVENT_NOTIFY: &str = "event/notify";
pub const METHOD_EVENT_ACK: &str = "event/ack";
pub const METHOD_EVENT_TRUNCATED: &str = "event/truncated";
pub const METHOD_SIGNAL_ABORT: &str = "signal/abort";
pub const METHOD_SHUTDOWN: &str = "unit/shutdown";
pub const METHOD_MANIFEST: &str = "manifest/report";
pub const METHOD_SERVICE_CALL: &str = "service/call";
pub const METHOD_SERVICE_RESULT: &str = "service/result";
pub const METHOD_CAPABILITY: &str = "report/capability";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcFrame {
    pub jsonrpc: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum HookPhase {
    Before,
    After,
    Decide,
    Transform,
    Notify,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum HookMode {
    Chain,
    Notify,
    Decide,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum OutcomeKind {
    Ok,
    Thrown,
    Infrastructure,
    NotRun,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum PatchOp {
    Add,
    Replace,
    Remove,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum DecisionKind {
    Allow,
    Deny,
    Ask,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum AbortScope {
    Hook,
    Tool,
    Sdk,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum HookFrame {
    Callback,
    Fallback,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum GrantKind {
    Sdk,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AdapterStatusKind {
    Ok,
    Degraded,
    Unsupported,
}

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
                data: Some(serde_json::json!({
                    "reason": stale_reason(self.kind)
                })),
            })
            .clone()
    }
}

fn stale_code(kind: SidecarErrorKind) -> i32 {
    match kind {
        SidecarErrorKind::InvalidRequest => -32602,
        SidecarErrorKind::ProtocolMismatch => -32001,
        _ => -32004,
    }
}

fn stale_message(kind: SidecarErrorKind) -> &'static str {
    match kind {
        SidecarErrorKind::InvalidRequest => "invalid_request",
        SidecarErrorKind::ProtocolMismatch => "protocol_mismatch",
        SidecarErrorKind::NodeUnavailable => "node unavailable",
        SidecarErrorKind::TransportUnavailable => "transport unavailable",
        SidecarErrorKind::HandshakeTimeout | SidecarErrorKind::RequestTimeout => "stale",
        SidecarErrorKind::WorkerGone | SidecarErrorKind::Internal => "stale",
    }
}

fn stale_reason(kind: SidecarErrorKind) -> &'static str {
    match kind {
        SidecarErrorKind::HandshakeTimeout | SidecarErrorKind::RequestTimeout => "frame.stale",
        _ => "worker.gone",
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookContext {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "agentID", skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invoke: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame: Option<HookFrame>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookGrant {
    pub grant_id: String,
    pub kind: GrantKind,
    pub session_ids: Vec<String>,
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdapterDeclaration {
    pub ecosystem: String,
    pub api: String,
    pub baseline: String,
    pub accepts: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdapterStatus {
    pub ecosystem: String,
    pub status: AdapterStatusKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IsolationInfo {
    pub env_filtered: bool,
    pub channel: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeParams {
    pub protocol_versions: Vec<String>,
    pub ecosystem: String,
    pub debug: bool,
    pub workspace: PathBuf,
    pub adapters: Vec<AdapterDeclaration>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResult {
    pub protocol_version: String,
    pub adapters: Vec<AdapterStatus>,
    pub methods: Vec<String>,
    pub isolation: IsolationInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginLoadRequest {
    pub plugin_id: String,
    pub ecosystem: String,
    pub entry: PathBuf,
    pub directory: PathBuf,
    pub worktree: PathBuf,
    pub scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_digest: Option<String>,
    pub init: serde_json::Value,
    pub grants: Vec<HookGrant>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginLoadResponse {
    pub plugin_id: String,
    pub load_seq: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookDeclaration {
    pub event: String,
    pub phase: HookPhase,
    pub hook: String,
    pub mode: HookMode,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDeclaration {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

#[derive(Debug, Clone)]
pub struct PluginTool {
    pub plugin_id: String,
    pub tool: ToolDeclaration,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandDeclaration {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestReport {
    pub plugin_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_digest: Option<String>,
    pub hooks: Vec<HookDeclaration>,
    pub tools: Vec<ToolDeclaration>,
    pub commands: Vec<CommandDeclaration>,
    pub subscriptions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookPatch {
    pub op: PatchOp,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookDecision {
    pub kind: DecisionKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginOutcome {
    pub plugin_id: String,
    pub outcome: OutcomeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch: Option<Vec<HookPatch>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<HookDecision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookInvokeRequest {
    pub batch: Vec<String>,
    pub hooks: Vec<String>,
    pub event: String,
    pub phase: HookPhase,
    pub call_id: String,
    pub data: serde_json::Value,
    pub undef: Vec<String>,
    pub pinned: Vec<String>,
    pub ctx: HookContext,
    pub budget_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookInvokeResponse {
    pub plugins: Vec<PluginOutcome>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolContext {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub call_id: String,
    pub directory: String,
    pub worktree: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolExecuteRequest {
    pub plugin_id: String,
    pub tool: String,
    pub args: serde_json::Value,
    pub context: ToolContext,
    pub budget_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolExecuteResponse {
    pub output: String,
    #[serde(rename = "isError")]
    pub is_error: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbortRequest {
    pub call_id: String,
    pub scope: AbortScope,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceCall {
    pub plugin_id: String,
    pub service: String,
    pub method: String,
    pub args: serde_json::Value,
    pub ctx: HookContext,
    pub service_seq: String,
    pub call_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceResult {
    pub service_seq: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ServiceErrorBody>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceErrorBody {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventNotify {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_ids: Option<Vec<String>>,
    #[serde(rename = "type")]
    pub event_type: String,
    pub timestamp: String,
    pub replayed: bool,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventAck {
    pub plugin_id: String,
    pub cursor: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventTruncated {
    pub plugin_id: String,
    pub cursor: String,
    pub dropped_count: u64,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct SidecarSnapshot {
    pub state: SidecarState,
    pub plugins: Vec<String>,
    pub inflight: usize,
    pub last_event_id: Option<String>,
}

pub fn sdk_whitelist() -> BTreeSet<&'static str> {
    SDK_METHODS.into_iter().collect()
}
