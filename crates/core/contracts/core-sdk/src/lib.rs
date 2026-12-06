//! CodeAgent 本机公开协议客户端。
//!
//! SDK 只依赖公开协议和公共标识，不访问服务端 AppState 或 SQLite。

pub use client::{ModelCatalogClient, UpdateStream};
/// Versioned transport DTOs, independent of Cordis and server implementations.
pub use core_wire as protocol;
pub use core_wire::{ProviderConfigProvider, ProviderConfigProvidersResult};

mod approval_operator;
mod browser_bootstrap;
mod client;
mod maintenance;
mod maintenance_operator;
mod model;
mod model_credential_operator;
mod plugin_operator;
mod profile_operator;
mod sse;
mod subscription;
mod transport;
mod wire;
mod worker_dependencies;
mod worker_fault;
mod worker_resources;

pub use approval_operator::{
    ApprovalOperator, ApprovalRenewalCandidate, ApprovalRenewalPage, ApprovalRenewalReceipt,
};
pub use browser_bootstrap::{BrowserBootstrap, BrowserConnectionCode};
pub use client::{
    ApprovalRenewal, BackupCommand, BackupConfirmation, BackupReport, BranchId, Client,
    CreateBranch, InstalledPlugin, InstalledPluginManifest, PendingApproval, PluginInstallReceipt,
    PluginInventory, PluginRejection, PluginRevocationView, SessionBranch,
    SessionDeleteConfirmation, SessionExportConfirmation, SessionExportReceipt,
};
/// 技能、提示词命令和斜杠命令调用的返回类型。这些方法返回的类型都出自
/// 契约包，这里在顶层重新导出，调用方不必再依赖契约包就能标注返回值。
pub use client::{
    CommandAllResponse, CommandRemoveResponse, SkillDetail, SkillDisableResponse,
    SkillEnableResponse, SkillExistsResponse, SkillInfo, SkillRemoveResponse,
    SkillValidateResponse, SlashCommandExecuteResponse, SlashCommandInfo,
};
pub use client::{
    DiagnosticsExportCommand, DiagnosticsExportConfirmation, DiagnosticsExportReceipt,
};
pub use client::{HealthCheckSource, HealthCheckStatus, ManualHealthReport, PluginHealthCheck};
pub use client::{
    InboxNotification, NotificationAckReceipt, NotificationAcknowledgement, NotificationPage,
};
pub use client::{
    PluginRecoveryIssueEvidence, RecoveryIssueEvidence, RecoveryReport, RecoverySessionEvidence,
    RecoverySnapshotEvidence,
};
pub use client::{
    SessionArtifactEntry, SessionArtifactPage, SessionCatalogEntry, SessionCatalogPage,
};
pub use core_wire::responses::command::CommandInfo;
pub use maintenance::MaintenanceClient;
pub use maintenance_operator::{
    MaintenanceAction, MaintenanceCommand, MaintenanceConfirmation, MaintenanceOperator,
    MaintenancePhase, MaintenanceStatus,
};
pub use model::*;
pub use model_credential_operator::{
    ModelCredentialCommand, ModelCredentialConfirmation, ModelCredentialReceipt,
    ModelCredentialStatus,
};
pub use plugin_operator::{
    PluginAction, PluginChange, PluginChangeConfirmation, PluginChangeReceipt,
    PluginEmergencyOperator, PluginEmergencyRevocation, PluginEmergencyRevocationProgress,
    PluginEmergencyRevocationReceipt, PluginEmergencyRevocationStatus, PluginOperator,
    PluginRuntime, WasiHealth, WasiHealthState, WasiResource, WorkerBreaker, WorkerConnection,
    WorkerHealth, WorkerHealthState, WorkerHealthWindow,
};
pub use profile_operator::{
    ProfileChange, ProfileCommand, ProfileConfirmation, ProfileHealth, ProfileOperator,
    ProfileRateLimit, ProfileReceipt, ProfileStatus,
};
pub use subscription::{
    EventSubscription, ResumedSubscription, SubscriptionSnapshot, SubscriptionTransport,
};
pub use worker_dependencies::{WorkerDependencies, WorkerDependencyState};
pub use worker_fault::{WorkerFault, WorkerFaultCode, WorkerFaultOrigin};
pub use worker_resources::WorkerResources;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("event state must be restored from a fresh snapshot")]
    EventStateResetRequired,
    #[error("CodeAgent requires a loopback address")]
    NonLoopback,
    #[error("invalid Bearer token")]
    InvalidToken,
    #[error("invalid command: {0:?}")]
    InvalidCommand(core_contracts::ValidationError),
    #[error("{0}")]
    Api(Box<ProblemDetails>),
    #[error("unexpected HTTP status {0}")]
    HttpStatus(u16),
    #[error("HTTP transport failed")]
    Http(#[source] hyper_util::client::legacy::Error),
    #[error("HTTP body failed")]
    Body(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("SSE stream failed")]
    Sse(#[source] hyper::Error),
    #[error("WebSocket transport failed")]
    WebSocket(#[source] Box<tokio_tungstenite::tungstenite::Error>),
    #[error("invalid JSON response")]
    Decode(#[source] serde_json::Error),
    #[error("service did not respond before the request deadline")]
    Timeout,
    #[error("response exceeds the client's size limit")]
    ResponseTooLarge,
    #[error("incompatible protocol version {0}")]
    ProtocolVersion(String),
    #[error("{0}")]
    Protocol(&'static str),
}
