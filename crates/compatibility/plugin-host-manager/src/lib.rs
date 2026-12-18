//! 内核一侧的插件宿主单元管理：按需拉起与空闲回收单元进程，经唯一一条通道分发边界协议。

pub mod patch;
pub mod protocol;
pub mod registry;
pub mod runtime;
pub mod service;
pub mod standard;
pub mod transport;

pub use patch::{PINNED_POINTERS, PatchApplyError, apply_patches};
pub use protocol::{
    AbortRequest, AbortScope, ActiveNotify, ActiveSession, AdapterDeclaration, AdapterStatus,
    AdapterStatusKind, CommandDeclaration, DecisionKind, EventAck, EventNotify, EventTruncated,
    GrantKind, HookContext, HookDeclaration, HookFrame, HookGrant, HookInvokeRequest,
    HookInvokeResponse, HookMode, HookPatch, HookPhase, JsonRpcError, JsonRpcFrame, ManifestReport,
    OutcomeKind, PROTOCOL_VERSION, PatchOp, PluginLoadRequest, PluginLoadResponse, PluginOutcome,
    PluginTool, RestartReason, SDK_METHODS, ServiceCall, ServiceErrorBody, ServiceResult,
    SidecarError, SidecarErrorKind, SidecarSnapshot, SidecarState, ToolContext, ToolDeclaration,
    ToolExecuteRequest, ToolExecuteResponse,
};
pub use protocol::{CapabilityReport, HookDecision, PluginUnloadRequest};
pub use registry::{LoadedPlugin, PluginRegistry};
pub use runtime::{
    DEFAULT_IDLE_EXIT_SECS, ExtensionPolicy, HookAudience, IDLE_EXIT_RANGE_SECS, SessionFilter,
    SidecarBridge, SidecarPolicy,
};
pub use service::SidecarServiceRouter;
pub use standard::{STANDARD_EVENTS, StandardEvent, standard_event, standard_mode};
pub use transport::{
    CHANNEL_PIPE_ENV, SidecarReader, SidecarTransport, SidecarWriter, UnitProcessTransport,
};
