//! Recovery report HTTP boundary for the operations plugin.
//!
//! The host publishes one [`RecoveryReportSource`] per startup instance. The
//! handlers keep the authenticated request extensions alive while a read-only
//! scan runs on the blocking pool, so a cancelled request cannot release the
//! host's instance lease before the scan exits.

pub mod plugin;
pub mod report;

use crate::PLUGIN_ID;
use agent_plugin_http::{DeclaredRoute, HttpRegistrar, Method};
use agent_runtime_contracts::maintenance::OperatorMaintenancePhase;
use agent_runtime_contracts::recovery::{
    RecoveryError, RecoveryEvidence, RecoveryReport, RecoveryStore, RecoveryStoreError,
    RuntimeStorageFault,
};
use agent_runtime_contracts::services::{
    PrimaryWatchService, RecoveryEvidenceServiceBackend, RecoveryServiceError, RecoveryStoreService,
};
use axum::{
    Json,
    extract::Request,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use cordis_plugin_sdk::{Context, PluginRunContext};
use core_runtime_services::http_server::RequestPrincipal;
use core_runtime_services::maintenance::MaintenanceControl;
use core_wire::{ErrorResponse, RecoveryResponse};
use std::{io, sync::Arc};
use updates_and_operations_contracts::recovery::{
    RecoveryReportSource, RecoveryReportSourceBackend,
};

pub use plugin::RecoveryEvidencePlugin;
pub use report::{ReportView, project, summary};

pub const REPORT_PATH: &str = "/api/v1/recovery/report";
pub const SUMMARY_PATH: &str = "/api/v1/recovery";
const UNAVAILABLE: &str = "recovery evidence is unavailable";

/// Routes served by this plugin even while it is not mounted.
pub const HTTP_ROUTES: &[DeclaredRoute] = &[
    DeclaredRoute {
        method: Method::GET,
        path: REPORT_PATH,
        plugin_id: PLUGIN_ID,
        unavailable_message: UNAVAILABLE,
    },
    DeclaredRoute {
        method: Method::GET,
        path: SUMMARY_PATH,
        plugin_id: PLUGIN_ID,
        unavailable_message: UNAVAILABLE,
    },
];

#[derive(Clone)]
pub(crate) struct RecoveryReportBackend {
    schema: String,
    storage: Arc<RecoveryStoreService>,
    lease: Option<Arc<dyn Send + Sync>>,
}

impl RecoveryReportBackend {
    pub(crate) fn new(schema: String, storage: Arc<RecoveryStoreService>) -> Self {
        Self {
            schema,
            storage,
            lease: None,
        }
    }
}

impl RecoveryReportSourceBackend for RecoveryReportBackend {
    fn snapshot_schema_version(&self) -> &str {
        &self.schema
    }

    fn scan_evidence(&self) -> Result<RecoveryEvidence, RecoveryServiceError> {
        self.storage
            .scan_recovery_evidence(&self.schema)
            .map_err(RecoveryError::from)
            .map_err(RecoveryServiceError::from)
    }

    fn scan_summary(&self) -> Result<RecoveryReport, RecoveryServiceError> {
        self.storage
            .scan_recovery(&self.schema)
            .map_err(RecoveryError::from)
            .map_err(RecoveryServiceError::from)
    }

    fn runtime_fault(&self) -> Option<RuntimeStorageFault> {
        self.storage.runtime_fault()
    }

    fn instance_lease(&self) -> Option<Arc<dyn Send + Sync>> {
        self.lease.clone()
    }
}

impl RecoveryEvidenceServiceBackend for RecoveryReportBackend {
    fn scan(&self) -> Result<RecoveryEvidence, RecoveryServiceError> {
        RecoveryReportSourceBackend::scan_evidence(self)
    }

    fn scan_summary(&self) -> Result<RecoveryReport, RecoveryServiceError> {
        RecoveryReportSourceBackend::scan_summary(self)
    }
}

#[derive(Clone)]
struct RouteState {
    source: Arc<RecoveryReportSource>,
    context: Context,
}

pub(crate) fn register(
    ctx: &PluginRunContext,
    registrar: &HttpRegistrar,
    source: Arc<RecoveryReportSource>,
    context: Context,
) -> io::Result<()> {
    let report = RouteState {
        source: source.clone(),
        context: context.clone(),
    };
    registrar.register(ctx, Method::GET, REPORT_PATH, move |request: Request| {
        let state = report.clone();
        async move { report_route(state, request).await }
    })?;
    let summary = RouteState { source, context };
    registrar.register(ctx, Method::GET, SUMMARY_PATH, move |request: Request| {
        let state = summary.clone();
        async move { summary_route(state, request).await }
    })?;
    Ok(())
}

async fn report_route(state: RouteState, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    drop(body);
    let principal = parts.extensions.get::<RequestPrincipal>().cloned();
    let headers = parts.headers.clone();
    if principal != Some(RequestPrincipal::Launcher) || browser_request(&headers) {
        return launcher_required();
    }
    let maintenance = maintenance_state(&state.context, &state.source).await;
    let lease = state.source.instance_lease();
    let source = state.source.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _lease = lease;
        // 保留宿主鉴权写入的请求扩展：实例租约随请求扩展存活，取消请求也不能
        // 让只读扫描在租约释放后继续运行。
        let _parts = parts;
        source.scan_evidence()
    })
    .await
    .unwrap_or(Err(RecoveryServiceError::Unavailable));
    match result {
        Ok(evidence) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(project(&evidence, maintenance)),
        )
            .into_response(),
        Err(error) => scan_problem(error),
    }
}

async fn summary_route(state: RouteState, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    drop(body);
    let maintenance = maintenance_state(&state.context, &state.source).await;
    let lease = state.source.instance_lease();
    let source = state.source.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _lease = lease;
        let _parts = parts;
        source.scan_summary()
    })
    .await
    .unwrap_or(Err(RecoveryServiceError::Unavailable));
    match result {
        Ok(report) => Json(summary(&report, maintenance)).into_response(),
        Err(error) => scan_problem(error),
    }
}

/// 独立 `core_bootstrap::router` 使用的兼容路由；处理器与插件激活时相同。
pub fn standalone_routes(store: Option<Arc<RecoveryStoreService>>, schema: &str) -> axum::Router {
    let source = store.map(|storage| {
        RecoveryReportSource::new(RecoveryReportBackend::new(schema.to_owned(), storage))
    });
    let summary = source;
    axum::Router::new()
        .route(
            REPORT_PATH,
            axum::routing::get(|| async { launcher_required() }),
        )
        .route(
            SUMMARY_PATH,
            axum::routing::get(move || {
                let source = summary.clone();
                async move { standalone_summary(source).await }
            }),
        )
}

async fn standalone_summary(source: Option<RecoveryReportSource>) -> Response {
    let Some(source) = source else {
        return Json(RecoveryResponse {
            state: "Ready".into(),
            sessions_checked: 0,
            issues: 0,
            recoverable_turns: 0,
        })
        .into_response();
    };
    if let Some(fault) = source.runtime_fault() {
        return scan_problem(RecoveryServiceError::Recovery(RecoveryError::Storage(
            RecoveryStoreError::RuntimeFault(fault),
        )));
    }
    match source.scan_summary() {
        Ok(report) => Json(summary(&report, false)).into_response(),
        Err(error) => scan_problem(error),
    }
}

async fn maintenance_state(context: &Context, source: &RecoveryReportSource) -> bool {
    if source.runtime_fault().is_some() {
        return true;
    }
    let control = match context.get::<MaintenanceControl>() {
        Ok(control) => control,
        Err(_) => {
            // 启动维护会撤下运维控制和主库观察服务。正常运行且带存储的服务
            // 总会发布主库观察服务，因此两者都缺席时按启动维护投影。
            return context.get::<PrimaryWatchService>().is_err();
        }
    };
    let Ok(control) = control.call(|service, _| service.clone()) else {
        return false;
    };
    control
        .status()
        .await
        .map(|state| state.phase != OperatorMaintenancePhase::Ready)
        .unwrap_or(false)
}

fn browser_request(headers: &HeaderMap) -> bool {
    headers.contains_key(header::ORIGIN)
        || headers.contains_key(header::COOKIE)
        || headers.contains_key("x-codeagent-csrf")
        || headers
            .keys()
            .any(|name| name.as_str().starts_with("sec-fetch-"))
}

fn launcher_required() -> Response {
    problem(
        StatusCode::FORBIDDEN,
        "permission_denied",
        "a trusted native launcher is required",
        false,
    )
}

fn scan_problem(error: RecoveryServiceError) -> Response {
    let maintenance = matches!(
        error,
        RecoveryServiceError::Recovery(RecoveryError::Storage(RecoveryStoreError::RuntimeFault(_)))
    );
    // 普通摘要和启动器证据都只暴露稳定错误，避免把数据库路径带入响应。
    let detail = if maintenance {
        "primary storage requires maintenance"
    } else {
        "recovery scan unavailable"
    };
    problem(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        detail,
        !maintenance,
    )
}

fn problem(status: StatusCode, code: &str, detail: &str, retryable: bool) -> Response {
    (
        status,
        Json(ErrorResponse::new(code, detail, retryable).with_status(status)),
    )
        .into_response()
}
