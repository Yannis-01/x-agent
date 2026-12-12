//! CodeAgent Core sidecar runtime for TypeScript extension hooks.

pub mod patch;
pub mod protocol;
pub mod registry;
pub mod runtime;
pub mod service;
pub mod standard;
pub mod transport;

pub use patch::{PINNED_POINTERS, PatchApplyError, apply_patches};
pub use protocol::{
    AbortRequest, AbortScope, AdapterDeclaration, AdapterStatus, AdapterStatusKind,
    CommandDeclaration, DecisionKind, EventAck, EventNotify, EventTruncated, GrantKind,
    HookContext, HookDeclaration, HookFrame, HookGrant, HookInvokeRequest, HookInvokeResponse,
    HookMode, HookPatch, HookPhase, JsonRpcError, JsonRpcFrame, ManifestReport, OutcomeKind,
    PROTOCOL_VERSION, PatchOp, PluginLoadRequest, PluginLoadResponse, PluginOutcome, PluginTool,
    RestartReason, SDK_METHODS, ServiceCall, ServiceErrorBody, ServiceResult, SidecarError,
    SidecarErrorKind, SidecarSnapshot, SidecarState, ToolContext, ToolDeclaration,
    ToolExecuteRequest, ToolExecuteResponse,
};
pub use registry::{LoadedPlugin, PluginRegistry};
pub use runtime::{SidecarBridge, SidecarPolicy};
pub use service::SidecarServiceRouter;
pub use standard::{STANDARD_EVENTS, StandardEvent, standard_event, standard_mode};
pub use transport::{NodeProcessTransport, SidecarTransport};
