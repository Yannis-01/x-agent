//! 原生健康观察与本机探测。每个结果只服务于本次请求。

use super::{
    LocalService, ShutdownSignal,
    plugin_admin_runtime::{PluginAdminHandle, PluginAdminRegistry},
    wait_for_shutdown,
    wasi_online::{WasiHealthView, WasiOnline},
    worker_health::{FixedWorkerHealth, PluginDependencies, WorkerProbeTarget, WorkerResources},
};
use crate::service::builtin_runtime::BuiltinRuntimeObserver;
use crate::{ErrorResponse, write_json::WriteJson};
use axum::{
    Extension, Json, Router,
    extract::DefaultBodyLimit,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use codeagent_plugin_sandbox_isolation::worker_host::WorkerFault;
use codeagent_plugin_session_management::storage::SqliteStore;
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use std::{fs::File, sync::Arc, time::Duration};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    time::timeout,
};

const PATH: &str = "/api/v1/status/health-check";
const MAX_PLUGINS: usize = 32;

mod model;
#[cfg(test)]
#[path = "../../tests/unit/service/manual_health/tests.rs"]
mod tests;

#[derive(Clone)]
pub(crate) struct Context {
    runtime: BuiltinRuntimeObserver,
    store: Option<SqliteStore>,
    registry: PluginAdminRegistry,
    fixed: Option<FixedWorkerHealth>,
    wasi: Option<WasiOnline>,
    model: Option<model::ModelProbe>,
    budget: Duration,
    permits: Arc<Semaphore>,
    instance_lock: Arc<File>,
    maintenance: bool,
}

pub(super) struct ExitCheckLease {
    _instance_lock: Arc<File>,
    permit: Arc<OwnedSemaphorePermit>,
}

impl ExitCheckLease {
    pub(super) fn new(instance_lock: Arc<File>, permit: OwnedSemaphorePermit) -> Self {
        Self {
            _instance_lock: instance_lock,
            permit: Arc::new(permit),
        }
    }
}

#[derive(Deserialize)]
#[serde(try_from = "serde_json::Map<String, serde_json::Value>")]
struct Command {}

impl TryFrom<serde_json::Map<String, serde_json::Value>> for Command {
    type Error = &'static str;

    fn try_from(fields: serde_json::Map<String, serde_json::Value>) -> Result<Self, Self::Error> {
        // 只接受对象，避免 Serde 的结构体序列表示也被当作空命令。
        if fields.is_empty() {
            Ok(Self {})
        } else {
            Err("manual health check requires an empty JSON object")
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CheckStatus {
    Healthy,
    Degraded,
    Unavailable,
    TimedOut,
    NotSelected,
    NotChecked,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CheckSource {
    Probe,
    Observation,
}

#[derive(Serialize)]
struct Report {
    process: CheckStatus,
    cordis: CheckStatus,
    sqlite: CheckStatus,
    external_dependencies: CheckStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_dependency: Option<CheckStatus>,
    plugins: Vec<PluginCheck>,
    plugins_truncated: bool,
}

#[derive(Serialize)]
struct PluginCheck {
    plugin_id: String,
    version: Option<String>,
    source: CheckSource,
    status: CheckStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    resources: Option<WorkerResources>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_fault: Option<WorkerFault>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dependencies: Option<PluginDependencies>,
}

pub(super) fn routes() -> Router {
    Router::new().route(PATH, post(check).layer(DefaultBodyLimit::max(128)))
}

impl Context {
    pub(super) fn reserve_exit_checks(&self) -> Option<ExitCheckLease> {
        let permit = self.permits.clone().try_acquire_owned().ok()?;
        Some(ExitCheckLease::new(self.instance_lock.clone(), permit))
    }

    pub(super) async fn ready_to_exit_maintenance(&self, lease: &ExitCheckLease) -> bool {
        let report = self.run(lease.permit.clone()).await;
        report.cordis == CheckStatus::Healthy
            && report.sqlite == CheckStatus::Healthy
            && !report.plugins_truncated
            && report.plugins.iter().all(|plugin| {
                matches!(
                    plugin.status,
                    CheckStatus::Healthy | CheckStatus::Degraded | CheckStatus::NotSelected
                )
            })
    }

    pub(super) fn for_service(
        service: &LocalService,
        registry: PluginAdminRegistry,
        fixed: Option<FixedWorkerHealth>,
    ) -> Self {
        Self {
            runtime: service.runtime.health_observer(),
            store: service.state.storage.clone(),
            registry,
            fixed,
            wasi: service.wasi_online.clone(),
            model: model::ModelProbe::for_service(service),
            budget: Duration::from_secs(
                service
                    .runtime_profile
                    .health_probe_deadline_seconds
                    .min(10),
            ),
            permits: Arc::new(Semaphore::new(1)),
            instance_lock: service.instance_lock.clone(),
            maintenance: service.maintenance,
        }
    }

    async fn run(&self, permit: Arc<OwnedSemaphorePermit>) -> Report {
        let runtime = self.runtime.snapshot();
        let cordis = if runtime.active_fibers == 0 {
            CheckStatus::Unavailable
        } else if runtime.pending_fibers + runtime.transitioning_fibers + runtime.unavailable_fibers
            == 0
        {
            CheckStatus::Healthy
        } else {
            CheckStatus::Degraded
        };
        let fixed = self
            .fixed
            .as_ref()
            .filter(|worker| self.registry.get(worker.plugin_id()).is_none());
        let limit = MAX_PLUGINS - usize::from(fixed.is_some());
        let (fixed_wasi, wasi_truncated) = self
            .wasi
            .as_ref()
            .map(|wasi| wasi.observe_fixed_batch(limit))
            .unwrap_or_default();
        let (adapters, managed_truncated) = self.registry.health_targets(limit - fixed_wasi.len());
        let registered = join_all(
            adapters
                .into_iter()
                .map(|adapter| self.check_plugin(adapter)),
        );
        let fixed = async {
            if let Some(worker) = fixed {
                return Some(
                    self.check_worker(worker.plugin_id().to_owned(), worker.manual_target())
                        .await,
                );
            }
            None
        };
        let (sqlite, mut plugins, fixed) =
            tokio::join!(self.check_sqlite(permit.clone()), registered, fixed);
        plugins.extend(fixed);
        plugins.extend(
            fixed_wasi
                .into_iter()
                .map(|(id, pin, health)| wasi_check(id, Some(pin.version), &health)),
        );
        plugins.sort_unstable_by(|a, b| a.plugin_id.cmp(&b.plugin_id));
        Report {
            process: CheckStatus::Healthy,
            cordis,
            sqlite,
            external_dependencies: CheckStatus::NotChecked,
            model_dependency: None,
            plugins,
            plugins_truncated: wasi_truncated || managed_truncated,
        }
    }

    async fn check_sqlite(&self, permit: Arc<OwnedSemaphorePermit>) -> CheckStatus {
        let Some(store) = self.store.clone() else {
            return CheckStatus::Unavailable;
        };
        let lease = self.instance_lock.clone();
        // 同步 SQLite 读取可能晚于 HTTP 超时退出。保留全局名额与实例锁直到读取收束。
        let read = tokio::task::spawn_blocking(move || {
            let (_permit, _lease) = (permit, lease);
            store.status_observation(false)
        });
        match timeout(self.budget, read).await {
            Ok(Ok(Ok(_))) => CheckStatus::Healthy,
            Err(_) => CheckStatus::TimedOut,
            _ => CheckStatus::Unavailable,
        }
    }

    async fn check_plugin(&self, adapter: PluginAdminHandle) -> PluginCheck {
        let id = adapter.plugin_id().to_owned();
        match timeout(self.budget, self.registered_plugin(&id, adapter)).await {
            Ok(result) => result,
            Err(_) => PluginCheck {
                plugin_id: id,
                version: None,
                source: CheckSource::Observation,
                status: CheckStatus::TimedOut,
                resources: None,
                last_fault: None,
                dependencies: None,
            },
        }
    }

    async fn registered_plugin(&self, id: &str, adapter: PluginAdminHandle) -> PluginCheck {
        match adapter.observe_wasi_runtime(id).await {
            Ok(Some((selection, health))) => {
                return wasi_check(id.to_owned(), selection.active_version, &health);
            }
            Err(_) => {
                return PluginCheck {
                    plugin_id: id.to_owned(),
                    version: None,
                    source: CheckSource::Observation,
                    status: CheckStatus::Unavailable,
                    resources: None,
                    last_fault: None,
                    dependencies: None,
                };
            }
            Ok(None) => {}
        }
        let (version, status) = match adapter.manual_worker_target().await {
            Ok(Some(target)) => return self.check_worker(id.to_owned(), target).await,
            Ok(None) => match adapter.admin_status(id).await {
                Ok(selection) => {
                    let status = if selection.active_version.is_some() {
                        CheckStatus::NotChecked
                    } else {
                        CheckStatus::NotSelected
                    };
                    (selection.active_version, status)
                }
                Err(_) => (None, CheckStatus::Unavailable),
            },
            Err(_) => (None, CheckStatus::Unavailable),
        };
        PluginCheck {
            plugin_id: id.to_owned(),
            version,
            source: CheckSource::Observation,
            status,
            resources: None,
            last_fault: None,
            dependencies: None,
        }
    }

    async fn check_worker(&self, plugin_id: String, target: WorkerProbeTarget) -> PluginCheck {
        let (source, status) = target.check(self.budget).await;
        let resources = target.resources();
        let last_fault = target.last_fault();
        let dependencies = target.dependencies();
        // 装配降级与探测窗口独立，也不覆盖更严重的探测结果。
        let status = if status == CheckStatus::Healthy
            && dependencies.is_some_and(PluginDependencies::is_degraded)
        {
            CheckStatus::Degraded
        } else {
            status
        };
        PluginCheck {
            plugin_id,
            version: target.version,
            source,
            status,
            resources,
            last_fault,
            dependencies,
        }
    }
}

fn wasi_check(plugin_id: String, version: Option<String>, health: &WasiHealthView) -> PluginCheck {
    let missing = health.missing_optional_services();
    let status = match health.state() {
        "ready" if missing > 0 => CheckStatus::Degraded,
        "ready" => CheckStatus::Healthy,
        "not_selected" => CheckStatus::NotSelected,
        _ => CheckStatus::Unavailable,
    };
    PluginCheck {
        plugin_id,
        version,
        source: CheckSource::Observation,
        status,
        resources: None,
        last_fault: None,
        dependencies: (missing > 0).then(|| PluginDependencies::from_counts(0, missing)),
    }
}

async fn check(
    Extension(context): Extension<Context>,
    shutdown: Option<Extension<ShutdownSignal>>,
    WriteJson(_): WriteJson<Command>,
) -> Response {
    if context.maintenance {
        return failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "manual health check is unavailable in maintenance",
        );
    }
    let Ok(permit) = context.permits.clone().try_acquire_owned() else {
        return failure(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "a manual health check is already running",
        );
    };
    // 探测和状态刷新分离，停机期间主动结束 HTTP 结果等待。
    tokio::select! {
        biased;
        () = wait_for_shutdown(shutdown.map(|Extension(signal)| signal)) =>
            failure(StatusCode::SERVICE_UNAVAILABLE, "unavailable", "local service is shutting down"),
        report = context.run_manual(Arc::new(permit)) => ([(header::CACHE_CONTROL, "no-store")], Json(report)).into_response(),
    }
}

fn failure(status: StatusCode, code: &str, detail: &str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(ErrorResponse::new(code, detail, true).with_status(status)),
    )
        .into_response()
}
