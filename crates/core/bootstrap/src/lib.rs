mod service {
    pub mod assemble;
}

pub use service::assemble::{AssembleError, RunningCore, assemble};

pub use core_bootstrap_runtime::{
    // Signature closure and host embedding.
    AssemblyContext, AssemblyPlanError, AssemblyRequest, HostAssembly, HostMount,
    LocalService, LocalServiceProfile, ShutdownError, ShutdownReason,
    // Default plan compatibility.
    assembly_plan,
    // Runtime status and agent-kernel modules.
    AgentKernelStartup, ReasonCode, RegisteredRoute, ServiceState, ServiceStatus, StatusFile,
    cutover, dual_read, host_adapter, migration, mount_sse_event_bus, platform_login,
    runtime_facade,
    // Builtin persistence and plugin operations.
    BuiltinPersistenceAction, BuiltinPersistencePhase, BuiltinPersistencePreview,
    BuiltinPersistenceStatus, BuiltinPluginStatus, BuiltinPluginTarget,
    builtin_persistence_receipt, builtin_persistence_status, builtin_plugin_receipt,
    builtin_plugin_status, confirm_builtin_persistence, confirm_builtin_plugin,
    preview_builtin_persistence, preview_builtin_plugin, install_local_plugin,
    revoke_local_plugin,
    // Worker, plugin inventory, and WASI bindings.
    InstalledPluginInventory, InstalledWorkerRuntime, WorkerBinding,
    initialize_local_worker_state, confirm_local_session_recovery, WasiMemoryBinding,
    WasiTextBinding, WasiTextCatalog, WasiTextGateway, VerifiedWorkerProvider,
    VerifiedWorkerTextTool, WorkerTextGateway,
    // Status observation.
    ActivityObservation, CordisObservation, RuntimeObservations, SqliteObservation,
    // Model catalog and persistence errors.
    AuthorizedModelCatalogQuery, ModelCatalogQuery, TurnPersistenceError,
    // Side effects and tool fingerprints.
    ArtifactGateway, compose_fingerprints,
    // Wire and host models.
    ApprovalRespondRequest, BackupRecoveryReadiness, BackupRecoveryTiming,
    CancelTurnRequest, CapabilitiesResponse, CapabilityHttpRequest, CreateSessionRequest,
    ErrorResponse, EventBatchResponse, EventQuery, EventView, HealthResponse,
    PolicyDecisionResponse, RecoveryResponse, ResumeTurnRequest, SessionResponse,
    SubmitTurnRequest, TurnResponse, ServiceStatusResponse, SessionSnapshotResponse,
    ServerState, SharedState,
    // Public modules.
    desktop_notifications, device_credentials, mock_runtime, observability, scheduler,
    turn_runner,
    // Root functions.
    router, system_time,
};
pub use core_bootstrap_cli as cli;
