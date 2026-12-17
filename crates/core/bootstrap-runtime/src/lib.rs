//! 本地 CodeAgent 服务的 Axum 传输适配器。处理器只负责 HTTP 边界，
//! Turn 语义统一委托给 `agent-app`。

pub mod build_info;
pub mod host;
mod runtime;
use crate::mock_runtime::application::AppError;
use axum::{
    Extension, Json, Router,
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use codeagent_plugin_authorization_and_approval::gateway::ApprovalResponse;
use codeagent_plugin_session_management::storage::{RuntimeStorageFault, SqliteStore};
use core_contracts::ErrorCategory;
use core_runtime_services::http_server::{DeviceIdentity, RequestPrincipal};
use std::time::SystemTime;

mod approval;
mod browser_auth;
mod browser_socket;
pub mod desktop_notifications;
pub mod device_credentials;
mod events;
mod memory_ranker;
/// v1 持久 Turn 引擎已从 `agent-runtime` 删除；宿主仍需要的类型与服务由这里的 mock 提供。
pub mod mock_runtime;
mod model_http;
mod model_inference;
mod model_provider_http;
mod model_scope;
mod models;
mod notifications;
pub mod observability;
pub(crate) mod plugin_admin;
mod plugin_installation;
pub use codeagent_plugin_extension_management::{install_local_plugin, revoke_local_plugin};
mod plugin_inventory;
mod tool_fingerprint;
pub use tool_fingerprint::compose_fingerprints;
mod wasi_memory;
mod wasi_tool;
pub use plugin_inventory::InstalledPluginInventory;
pub use wasi_memory::WasiMemoryBinding;
pub use wasi_tool::{WasiTextBinding, WasiTextCatalog, WasiTextGateway};
mod service;
pub use core_assembly as assembly_plan;
pub use core_bootstrap_agent_kernel::{
    AgentKernelStartup, cutover, dual_read, host_adapter, migration, runtime_facade,
};
pub use service::{
    AssemblyContext, AssemblyPlanError, AssemblyRequest, HostAssembly, HostMount,
    LocalServiceProfile, RegisteredRoute, ServingMode, ShutdownError, ShutdownReason,
    shutdown_outcome,
};
pub use service::{
    BuiltinPersistenceAction, BuiltinPersistencePhase, BuiltinPersistencePreview,
    BuiltinPersistenceStatus, BuiltinPluginStatus, BuiltinPluginTarget,
    builtin_persistence_receipt, builtin_persistence_status, builtin_plugin_receipt,
    builtin_plugin_status, confirm_builtin_persistence, confirm_builtin_plugin,
    preview_builtin_persistence, preview_builtin_plugin,
};
pub use service::{InstalledWorkerRuntime, WorkerBinding};
pub use service::{LocalService, ReasonCode, ServiceState, ServiceStatus, StatusFile};
pub use service::{confirm_local_session_recovery, initialize_local_worker_state};
pub use service::{mount_sse_event_bus, platform_login};
mod dispatch_supervisor;
mod dispatch_work;
mod maintenance;
mod persistence;
mod recovery_report;
pub mod scheduler;
mod side_effects;
mod slash_commands;
pub use side_effects::ArtifactGateway;
mod mcp_stdio;
mod status_observation;
pub use status_observation::{
    ActivityObservation, CordisObservation, RuntimeObservations, SqliteObservation,
};
mod text_tool_wire;
pub mod turn_runner;
mod turns;
mod worker_memory;
mod worker_provider;
mod worker_route;
mod worker_stateful;
mod worker_text_tool;
pub use worker_provider::VerifiedWorkerProvider;
pub use worker_text_tool::{VerifiedWorkerTextTool, WorkerTextGateway};
mod write_json;
pub use model_http::{AuthorizedModelCatalogQuery, ModelCatalogQuery};
pub use models::*;
pub use persistence::TurnPersistenceError;

pub fn router(state: ServerState) -> Router {
    let recovery = state.storage.clone().map(|store| {
        std::sync::Arc::new(agent_runtime_contracts::services::RecoveryStoreService::new(store))
    });
    router_with_transport(
        state,
        codeagent_plugin_configuration_and_feature_flags::Transport::default(),
        true,
    )
    .into_router()
    .merge(
        codeagent_plugin_updates_and_operations::recovery::standalone_routes(
            recovery,
            crate::persistence::SNAPSHOT_SCHEMA_VERSION,
        ),
    )
}

// Axum 为每个处理器留存一份路由状态。仅在请求提取 State 时生成业务视图。
pub(crate) type RouteState = core_bootstrap_transport::RouteState<ServerState>;

impl axum::extract::FromRef<RouteState> for ServerState {
    fn from_ref(state: &RouteState) -> Self {
        (*state.0).clone()
    }
}

impl core_bootstrap_transport::TransportState for ServerState {
    fn storage_fault(&self) -> Option<RuntimeStorageFault> {
        self.storage.as_ref().and_then(SqliteStore::runtime_fault)
    }
}

fn router_with_transport(
    state: ServerState,
    transport: codeagent_plugin_configuration_and_feature_flags::Transport,
    standalone_approval: bool,
) -> agent_plugin_http::HostRoutes {
    let context = state.lifecycle_context();
    let event_context = context.clone();
    let auth_token = state.auth_token.clone();
    let devices = state.devices.clone();
    let lifecycle = codeagent_plugin_http_server::server_lifecycle::routes(
        context,
        move |headers| {
            ServerState::identify_with_credentials(
                auth_token.as_deref(),
                devices.as_ref(),
                headers,
                device_credentials::TokenScope::Write,
            )
            .is_some()
        },
        move |event: codeagent_plugin_http_server::LifecycleEvent| {
            use core_runtime_services::event_scopes::EventScopesService;
            if let Some(context) = &event_context
                && let Ok(scopes) = context.get::<EventScopesService>()
                && let Ok(directory) = scopes.call(|service, _| service.clone())
            {
                let event_type = event.event_type;
                let payload = event.payload;
                // 进程级生命周期事实改走统一信封：经 process binding 落账并带
                // global_delivery，工作区视图也能读到（目标 8）。发布闭包是同步的，
                // 不能等待回执：派发后即返回，保持原直写口即发即忘的语义。
                tokio::spawn(async move {
                    if let Err(error) =
                        crate::service::process_events::publish(&directory, event_type, payload)
                            .await
                    {
                        tracing::warn!(
                            target: crate::service::process_events::LOG_TARGET,
                            error = ?error,
                            "server lifecycle event publication failed"
                        );
                    }
                });
            }
        },
    );
    let state = core_bootstrap_transport::RouteState(std::sync::Arc::new(state));
    let websocket = transport.websocket;
    // 集中维护所有版本化路由，确保各消费端使用同一协议表面。
    let mut routes = core_bootstrap_transport::RouterBuilder::new(state.clone(), transport)
        .route(
            "/health",
            agent_plugin_http::HostMethod::get(core_bootstrap_transport::health::<ServerState>),
        )
        .merge(
            codeagent_plugin_sdk_integration::capabilities::host_routes().route_layer(
                axum::middleware::from_fn_with_state(state.clone(), bind_capabilities),
            ),
        )
        .merge(plugin_admin::routes())
        .merge(approval::pending_routes(state.0.clone()))
        .merge(approval::renewal::routes(state.0.clone()))
        .route(
            "/api/v1/status",
            agent_plugin_http::HostMethod::get(get_status),
        );
    if standalone_approval {
        // 独立路由没有 HTTP 插件代次，直接合并生命周期处理器；托管模式由插件代次登记。
        routes = routes
            .merge(lifecycle)
            .merge(approval::standalone_routes(state.0.clone()));
    }
    if websocket {
        routes = routes.route(
            "/api/v1/sessions/{session_id}/events/ws",
            agent_plugin_http::HostMethod::get(events::stream_events_websocket),
        );
    }
    let routes = routes.into_routes();
    if standalone_approval {
        routes.layer(axum::middleware::from_fn_with_state(
            state.clone(),
            standalone_identity,
        ))
    } else {
        routes
    }
}

async fn standalone_identity(
    State(state): State<ServerState>,
    request: Request,
    next: Next,
) -> Response {
    let mut request = request;
    if let Some(identity) = state.identify(
        request.headers(),
        crate::device_credentials::TokenScope::Write,
    ) {
        match identity {
            RequestIdentity::Launcher => {
                request.extensions_mut().insert(RequestPrincipal::Launcher);
            }
            RequestIdentity::Device {
                owner_id,
                device_id,
            } => {
                request.extensions_mut().insert(RequestPrincipal::Device {
                    owner_id: owner_id.clone(),
                });
                request.extensions_mut().insert(DeviceIdentity {
                    owner_id,
                    device_id,
                });
            }
        }
    }
    next.run(request).await
}

fn validation_response(detail: &str, request_id: Option<&str>) -> axum::response::Response {
    let mut error = ErrorResponse::new("validation", detail, false);
    if let Some(request_id) = request_id {
        error = error.with_request_id(request_id);
    }
    (StatusCode::BAD_REQUEST, Json(error)).into_response()
}

async fn bind_capabilities(
    State(state): State<ServerState>,
    Extension(transport): Extension<codeagent_plugin_configuration_and_feature_flags::Transport>,
    diagnostics: Option<Extension<service::DiagnosticsAvailable>>,
    manual_health: Option<Extension<service::manual_health::Context>>,
    release: Option<Extension<service::releases::Available>>,
    access: Option<Extension<service::LocalAccess>>,
    mut request: Request,
    next: Next,
) -> Response {
    use codeagent_plugin_sdk_integration::capabilities::CapabilityInputs;

    request.extensions_mut().insert(CapabilityInputs {
        websocket: transport.websocket,
        sse: transport.sse,
        storage: state.storage.is_some(),
        diagnostics: diagnostics.is_some(),
        manual_health: manual_health.is_some(),
        release: release.is_some(),
        browser_identity: access.is_some() && state.devices.is_some(),
    });
    next.run(request).await
}

#[derive(Clone)]
struct DesktopDeliveryDirectory(std::path::PathBuf);

type StatusObservationExtensions = (
    Option<Extension<crate::service::builtin_runtime::BuiltinRuntimeObserver>>,
    Option<Extension<observability::event_connections::EventBacklog>>,
    Option<Extension<service::LocalAccess>>,
);

async fn get_status(
    State(state): State<ServerState>,
    mode: Option<Extension<ServiceState>>,
    backup: Option<Extension<service::backup_status::BackupStatus>>,
    launcher: Option<Extension<service::stop_control::TrustedLauncher>>,
    can_logout: Option<Extension<service::CanLogout>>,
    desktop: Option<Extension<DesktopDeliveryDirectory>>,
    (runtime, backlog, access): StatusObservationExtensions,
) -> Json<ServiceStatusResponse> {
    let active_sessions = state
        .lock_app()
        .map(|app| app.session_count())
        .unwrap_or_default();
    let desktop_notification_delivery = match desktop {
        Some(Extension(DesktopDeliveryDirectory(path))) => {
            tokio::task::spawn_blocking(move || desktop_notifications::read_status(&path))
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
        }
        None => None,
    };
    let event_bus = state.sse_event_bus().map(|bus| bus.observation());
    let store = state.storage;
    let initial_fault = store.as_ref().and_then(SqliteStore::runtime_fault);
    let mode = mode.map(|Extension(state)| match state {
        ServiceState::Maintenance => core_bootstrap_transport::Readiness::Maintenance,
        _ => core_bootstrap_transport::Readiness::Ready,
    });
    let initial_status = core_bootstrap_transport::readiness(mode, initial_fault);
    let mut observations = match runtime {
        Some(Extension(observer)) => Some(
            status_observation::collect(
                observer,
                store.clone().filter(|_| initial_fault.is_none()),
                initial_status == "ready",
                backlog
                    .filter(|_| launcher.is_some())
                    .map(|Extension(backlog)| backlog),
                access.map(|Extension(access)| access.instance_lease()),
            )
            .await,
        ),
        None => None,
    };
    if launcher.is_some()
        && let Some(observations) = &mut observations
    {
        if let (Some(delivery), Some(bus)) = (&mut observations.event_delivery, &event_bus) {
            delivery.sse.active_connections = bus.active_streams;
            delivery.sse.sampled_connections = 0;
            delivery.sse.pending_durable_events = 0;
            delivery.sse.max_pending_durable_events = 0;
        }
        observations.event_bus = event_bus;
    }
    let storage_fault = store.as_ref().and_then(SqliteStore::runtime_fault);
    let status = core_bootstrap_transport::readiness(mode, storage_fault);
    if storage_fault.is_some()
        && let Some(observations) = &mut observations
    {
        observations.activity = None;
        observations.sqlite = None;
        observations.event_delivery = None;
    }
    let backup = backup.map(|Extension(status)| status);
    let backup_retention_days = backup
        .as_ref()
        .filter(|_| status == "ready")
        .and_then(|backup| backup.retention_days);
    // 全量备份与停机权限独立展示。可写服务启用备份调度后才接受备份命令。
    let can_create_backup = launcher.is_some() && backup_retention_days.is_some();
    Json(ServiceStatusResponse {
        status,
        storage_fault,
        active_sessions,
        last_successful_full_backup_unix_seconds: backup
            .as_ref()
            .and_then(|status| status.completed_at()),
        backup_retention_days,
        last_backup_recovery: backup.and_then(|status| status.last_recovery),
        can_stop: launcher.is_some(),
        can_logout: can_logout.map(|_| true),
        can_create_backup,
        desktop_notification_delivery,
        observations,
    })
}

fn app_error_response(error: AppError, request_id: Option<String>) -> axum::response::Response {
    // 这里是统一的 HTTP 错误映射点，保证所有变更接口的状态和重试语义一致。
    let (status, body) = match error {
        AppError::QueueFull => (
            StatusCode::TOO_MANY_REQUESTS,
            ErrorResponse::new("queue_full", "session queue is full", true),
        ),
        AppError::UnknownSession | AppError::UnknownTurn => (
            StatusCode::NOT_FOUND,
            ErrorResponse::new("not_found", "resource not found", false),
        ),
        AppError::InvalidRequest => (
            StatusCode::BAD_REQUEST,
            ErrorResponse::new("validation", "invalid request", false),
        ),
        AppError::IdempotencyConflict => (
            StatusCode::CONFLICT,
            ErrorResponse::new(
                "conflict",
                "idempotency key was already used with different request data",
                false,
            ),
        ),
        AppError::VersionConflict { expected, actual } => (
            StatusCode::CONFLICT,
            ErrorResponse::new(
                "conflict",
                format!("turn version conflict, expected {expected}, actual {actual}"),
                true,
            ),
        ),
        AppError::InvalidState(state) => (
            StatusCode::CONFLICT,
            ErrorResponse::new("conflict", format!("invalid turn state: {state:?}"), true),
        ),
        AppError::Kernel(error) => match error.category() {
            ErrorCategory::ResourceExhausted => (
                StatusCode::TOO_MANY_REQUESTS,
                ErrorResponse::new("resource_exhausted", "turn budget exhausted", false),
            ),
            ErrorCategory::Cancelled => (
                StatusCode::from_u16(499).unwrap_or(StatusCode::BAD_REQUEST),
                ErrorResponse::new("cancelled", "turn was cancelled", false),
            ),
            _ => (
                StatusCode::CONFLICT,
                ErrorResponse::new("conflict", "turn state conflict", true),
            ),
        },
    };
    let body = if let Some(request_id) = request_id {
        body.with_request_id(request_id)
    } else {
        body
    };
    (status, Json(body)).into_response()
}

pub fn system_time() -> SystemTime {
    SystemTime::now()
}

#[cfg(test)]
#[path = "../tests/unit/tests.rs"]
mod tests;
