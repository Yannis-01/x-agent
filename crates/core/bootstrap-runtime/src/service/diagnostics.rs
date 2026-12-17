//! 可信启动器和已授权本机设备的诊断确认及短期下载入口。

use super::{
    LocalService, backup_status::BackupStatus, plugin_admin_runtime::PluginAdminRegistry,
    worker_health::FixedWorkerHealth,
};
use crate::{ErrorResponse, InstalledPluginInventory, RequestIdentity, write_json::WriteJson};
use axum::{
    Extension, Json,
    extract::{DefaultBodyLimit, Path},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use codeagent_plugin_configuration_and_feature_flags::PublishedProfile;
use codeagent_plugin_session_management::storage::SqliteStore;
use serde::Deserialize;
use std::{fs::File, sync::Arc};

/// 宿主侧只适配 HTTP 状态码；计数、快照与序列化格式由 runtime-diagnostics 插件提供。
pub(super) mod metrics {
    use axum::http::StatusCode;
    use codeagent_plugin_runtime_diagnostics::http_metrics;
    use std::time::Duration;

    pub use codeagent_plugin_runtime_diagnostics::http_metrics::Report;

    #[derive(Clone)]
    pub struct Metrics(http_metrics::Metrics);

    impl Metrics {
        pub fn new() -> Self {
            Self(http_metrics::Metrics::new())
        }

        pub fn snapshot(&self) -> Report {
            self.0.snapshot()
        }

        pub fn record(&self, status: StatusCode, elapsed: Duration) {
            self.0.record(status.as_u16(), elapsed);
        }
    }
}

mod registry;
mod snapshot;

const EXPORT_PATH: &str = "/api/v1/diagnostics/export";
const DOWNLOAD_PATH: &str = "/api/v1/diagnostics/exports/{id}";

#[derive(Clone)]
pub(crate) struct Available;

pub(super) fn is_diagnostic_route(method: &Method, pattern: &str) -> bool {
    matches!(
        (method, pattern),
        (&Method::POST, EXPORT_PATH) | (&Method::GET, DOWNLOAD_PATH)
    )
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Principal {
    Launcher,
    Device([u8; 32]),
}

impl From<&RequestIdentity> for Principal {
    fn from(identity: &RequestIdentity) -> Self {
        match identity {
            RequestIdentity::Launcher => Self::Launcher,
            RequestIdentity::Device { device_id, .. } => Self::Device(registry::digest(
                b"codeagent.diagnostic-export.device.v1",
                &[device_id.as_bytes()],
            )),
        }
    }
}

pub(super) fn routes() -> agent_plugin_http::HostRoutes {
    agent_plugin_http::HostRoutes::new()
        .route(
            EXPORT_PATH,
            agent_plugin_http::HostMethod::post(export).layer(DefaultBodyLimit::max(2048)),
        )
        .route(DOWNLOAD_PATH, agent_plugin_http::HostMethod::get(download))
}

#[derive(Clone)]
pub(super) struct Context {
    store: Option<SqliteStore>,
    instance_lock: Arc<File>,
    profile: Option<PublishedProfile>,
    backup: BackupStatus,
    inventory: Option<InstalledPluginInventory>,
    fixed_worker: Option<FixedWorkerHealth>,
    plugin_admins: PluginAdminRegistry,
    recovery_summary: Option<crate::persistence::RecoverySummary>,
    registry: registry::Registry,
    metrics: metrics::Metrics,
}

impl Context {
    pub(super) fn for_service(
        service: &LocalService,
        fixed_worker: Option<FixedWorkerHealth>,
        plugin_admins: PluginAdminRegistry,
        metrics: metrics::Metrics,
    ) -> Self {
        Self {
            store: service
                .state
                .storage
                .clone()
                .filter(|_| !service.maintenance),
            instance_lock: service.instance_lock.clone(),
            profile: service.published_profile(),
            backup: service.backup_status.clone(),
            inventory: service.plugin_inventory.clone(),
            fixed_worker,
            plugin_admins,
            recovery_summary: service.startup_recovery_summary,
            registry: registry::Registry::default(),
            metrics,
        }
    }

    pub(super) fn availability(&self) -> Option<Available> {
        self.store.as_ref().map(|_| Available)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Command {
    request_id: String,
    idempotency_key: String,
    confirmation_token: Option<String>,
}

async fn export(
    principal: Option<Extension<Principal>>,
    Extension(context): Extension<Context>,
    WriteJson(command): WriteJson<Command>,
) -> Response {
    let Some(Extension(principal)) = principal else {
        return problem(
            StatusCode::FORBIDDEN,
            "permission_denied",
            "local diagnostics permission required",
        );
    };
    if !valid_id(&command.request_id) || !valid_id(&command.idempotency_key) {
        return problem(
            StatusCode::BAD_REQUEST,
            "validation",
            "invalid diagnostic export command",
        );
    }
    if context.store.is_none() {
        return registry::Error::Unavailable.into_response();
    }
    match tokio::task::spawn_blocking(move || {
        // 即使客户端提前断开，也持有实例锁直到采集和审计完成。
        let _instance_lease = context.instance_lock.clone();
        let store = context.store.as_ref().ok_or(registry::Error::Unavailable)?;
        context.registry.export(principal, command, store, || {
            snapshot::capture(&context, store)
        })
    })
    .await
    {
        Ok(Ok(receipt)) => (
            StatusCode::ACCEPTED,
            [(header::CACHE_CONTROL, "no-store")],
            Json(receipt),
        )
            .into_response(),
        Ok(Err(error)) => error.into_response(),
        Err(_) => registry::Error::Unavailable.into_response(),
    }
}

async fn download(
    principal: Option<Extension<Principal>>,
    Extension(context): Extension<Context>,
    Path(id): Path<String>,
) -> Response {
    let Some(Extension(principal)) = principal else {
        return problem(
            StatusCode::FORBIDDEN,
            "permission_denied",
            "local diagnostics permission required",
        );
    };
    if context.store.is_none() || id.len() != 64 || !id.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return registry::Error::NotFound.into_response();
    }
    match context.registry.download(principal, &id) {
        Ok(bytes) => (
            [
                (header::CACHE_CONTROL, "no-store"),
                (header::CONTENT_TYPE, "application/zip"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"codeagent-diagnostics.zip\"",
                ),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            bytes,
        )
            .into_response(),
        Err(error) => error.into_response(),
    }
}

fn valid_id(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

fn problem(status: StatusCode, code: &str, detail: &str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(ErrorResponse::new(code, detail, status.is_server_error()).with_status(status)),
    )
        .into_response()
}
