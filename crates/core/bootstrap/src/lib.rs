//! 本地 CodeAgent 服务的 Axum 传输适配器。处理器只负责 HTTP 边界，
//! Turn 语义统一委托给 `agent-app`。

extern crate self as core_bootstrap;

const PRODUCT_VERSION: &str = match option_env!("CODEAGENT3_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};
pub mod cli;
mod runtime;
use crate::mock_runtime::application::AppError;
use axum::{
    Extension, Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use core_runtime_services::http_server::{DeviceIdentity, RequestPrincipal};
use codeagent_plugin_authorization_and_approval::gateway::{
    ApprovalResponse, GatewayError,
};
use codeagent_plugin_session_management::storage::{RuntimeStorageFault, SqliteStore};
use core_contracts::ErrorCategory;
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
mod server_lifecycle;
mod service;
pub use service::{AssemblyContext, HostAssembly, HostMount};
pub use service::{
    BuiltinPersistenceAction, BuiltinPersistencePhase, BuiltinPersistencePreview,
    BuiltinPersistenceStatus, BuiltinPluginStatus, BuiltinPluginTarget,
    builtin_persistence_receipt, builtin_persistence_status, builtin_plugin_receipt,
    builtin_plugin_status, confirm_builtin_persistence, confirm_builtin_plugin,
    preview_builtin_persistence, preview_builtin_plugin,
};
pub use service::{InstalledWorkerRuntime, WorkerBinding};
pub use service::{AgentKernelStartup, LocalService, ReasonCode, ServiceState, ServiceStatus, StatusFile};
pub use service::agent_kernel::{cutover, dual_read, host_adapter, migration, runtime_facade};
pub use service::{confirm_local_session_recovery, initialize_local_worker_state};
pub use service::{mount_sse_event_bus, platform_login};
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
    router_with_transport(
        state,
        codeagent_plugin_configuration_and_feature_flags::Transport::default(),
        true,
    )
}

fn router_with_transport(
    state: ServerState,
    transport: codeagent_plugin_configuration_and_feature_flags::Transport,
    standalone_approval: bool,
) -> Router {
    // 集中维护所有版本化路由，确保各消费端使用同一协议表面。
    let mut routes = Router::new()
        .route("/health", get(health))
        .route(model_http::CATALOG_PATH, get(model_http::get_v2_catalog))
        .route(model_http::MODELS_PATH, get(model_http::get_catalog))
        .route(
            model_http::SELECTION_PATH,
            get(model_http::get_session_model)
                .put(model_http::select_model)
                .layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .route(
            model_http::DEFAULT_MODEL_PATH,
            get(model_http::get_default_model)
                .put(model_http::set_default_model)
                .layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .route(
            "/api/v1/sessions/{session_id}/events",
            get(events::get_events),
        )
        .route(
            "/api/v1/sessions/{session_id}/turns",
            post(turns::submit_turn),
        )
        .route("/api/v1/turns/{turn_id}/cancel", post(turns::cancel_turn))
        .route("/api/v1/turns/{turn_id}/resume", post(turns::resume_turn))
        .route("/api/v1/capabilities", get(get_capabilities))
        .route("/api/v1/server/reload", post(server_lifecycle::reload))
        .route("/api/v2/server/reload", post(server_lifecycle::reload))
        .route("/api/v1/instance/dispose", post(server_lifecycle::dispose))
        .route("/api/v2/instance/dispose", post(server_lifecycle::dispose))
        .route("/api/v1/plugins", get(plugin_inventory::list_plugins))
        // 斜杠命令的执行仍由组合根提供：`Submit` 分支依赖尚未契约化的 Turn
        // 接纳协调。查询接口与 v2 会话命令入口由 slash-command 插件登记。
        .route(
            "/api/v1/slash-command/execute",
            post(slash_commands::execute_command),
        )
        .route(
            "/api/v2/slash-command/execute",
            post(slash_commands::execute_command),
        )
        .merge(plugin_admin::routes())
        .route(approval::owner::READ_PATH, get(approval::owner::pending))
        .route(
            "/api/v1/approvals/{approval_id}/renew",
            post(approval::renewal::request),
        )
        .route(
            approval::renewal::CANDIDATES_PATH,
            get(approval::renewal::list_candidates),
        )
        .route(
            recovery_report::SUMMARY_PATH,
            get(recovery_report::get_summary),
        )
        .route(recovery_report::PATH, get(recovery_report::get))
        .route("/api/v1/status", get(get_status));
    if standalone_approval {
        routes = routes
            .merge(approval::standalone_routes(state.clone()))
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                standalone_identity,
            ));
    }
    if transport.websocket {
        routes = routes
            .route(
                "/api/v1/sessions/{session_id}/events/ws",
                get(events::stream_events_websocket),
            );
    }
    routes.layer(Extension(transport)).with_state(state)
}

async fn standalone_identity(
    State(state): State<ServerState>,
    request: Request,
    next: Next,
) -> Response {
    let mut request = request;
    if let Some(identity) =
        state.identify(request.headers(), crate::device_credentials::TokenScope::Write)
    {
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
                request
                    .extensions_mut()
                    .insert(DeviceIdentity { owner_id, device_id });
            }
        }
    }
    next.run(request).await
}

async fn health(
    State(state): State<ServerState>,
    mode: Option<Extension<ServiceState>>,
) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: readiness(
            mode,
            state.storage.as_ref().and_then(SqliteStore::runtime_fault),
        ),
        service: "codeagent",
    })
}

async fn sdk_health(
    State(state): State<ServerState>,
    mode: Option<Extension<ServiceState>>,
) -> (StatusCode, Json<serde_json::Value>) {
    let healthy = readiness(
        mode,
        state.storage.as_ref().and_then(SqliteStore::runtime_fault),
    ) == "ready";
    let status = if healthy {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        Json(serde_json::json!({ "healthy": healthy, "version": env!("CARGO_PKG_VERSION") })),
    )
}

fn validation_response(detail: &str, request_id: Option<&str>) -> axum::response::Response {
    let mut error = ErrorResponse::new("validation", detail, false);
    if let Some(request_id) = request_id {
        error = error.with_request_id(request_id);
    }
    (StatusCode::BAD_REQUEST, Json(error)).into_response()
}

async fn get_capabilities(
    State(state): State<ServerState>,
    Extension(transport): Extension<codeagent_plugin_configuration_and_feature_flags::Transport>,
    diagnostics: Option<Extension<service::DiagnosticsAvailable>>,
    manual_health: Option<Extension<service::manual_health::Context>>,
    release: Option<Extension<service::releases::Available>>,
    access: Option<Extension<service::LocalAccess>>,
) -> Json<CapabilitiesResponse> {
    let mut transports = vec!["http"];
    if transport.websocket {
        transports.push("websocket");
    }
    if transport.sse {
        transports.push("sse");
    }
    let mut features = vec![
        "sessions",
        "turns",
        "prompt_async",
        "session_abort",
        "durable_events",
        "event_cursor",
        "notification_inbox",
        "plugin_routing",
        "recovery_report",
    ];
    if state.storage.is_some() {
        features.extend(["session_catalog", "session_branches"]);
    }
    if diagnostics.is_some() {
        features.push("diagnostics_export");
    }
    if manual_health.is_some() {
        features.push("manual_health_check");
    }
    if release.is_some() {
        features.extend([
            updates_and_operations_contracts::wire::FEATURE,
            updates_and_operations_contracts::wire::APPLY_FEATURE,
        ]);
    }
    if transport.websocket && access.is_some() && state.devices.is_some() {
        features.push("browser_websocket_events");
    }
    Json(CapabilitiesResponse {
        protocol_version: "codeagent.v1",
        transports,
        features,
    })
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
    let initial_status = readiness(mode, initial_fault);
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
    let status = readiness(mode, storage_fault);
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

fn readiness(
    mode: Option<Extension<ServiceState>>,
    storage_fault: Option<RuntimeStorageFault>,
) -> &'static str {
    if storage_fault.is_some() || matches!(mode, Some(Extension(ServiceState::Maintenance))) {
        "maintenance"
    } else {
        "ready"
    }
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
