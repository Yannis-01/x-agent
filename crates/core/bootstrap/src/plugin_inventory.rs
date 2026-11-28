//! 已安装插件的只读 HTTP 投影。

use crate::{ErrorResponse, ServerState, plugin_installation::open_store};
use axum::{
    Extension, Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use codeagent_plugin_extension_management::{
    ActivationError, InstalledPluginList, PluginActivation, PluginActivationMigration,
    PluginInstallationStore, PluginManagerService, PluginManifest, PluginPackagePin,
    TrustedKeyRing, VerifiedPluginPackage,
};
use std::{
    io,
    path::Path,
    sync::{Arc, Mutex},
};

mod composition;
mod dispatch_fence;
mod emergency;
mod installation_audit;
mod revocation;
mod wasi_invocations;
mod worker_processes;

pub(crate) use dispatch_fence::PluginDispatchFence;
pub(crate) use wasi_invocations::WasiDispatchFence;

#[derive(Clone)]
pub struct InstalledPluginInventory {
    store: Arc<PluginInstallationStore>,
    trust: Arc<TrustedKeyRing>,
    composition: Arc<Mutex<composition::RuntimeComposition>>,
    workers: Arc<worker_processes::WorkerProcesses>,
    wasi_invocations: Arc<wasi_invocations::WasiInvocations>,
}

impl InstalledPluginInventory {
    pub(super) fn diagnostic_list(&self, limit: usize) -> io::Result<(InstalledPluginList, bool)> {
        self.store
            .list_verified_bounded(&self.trust, limit)
            .map_err(io::Error::other)
    }

    pub(crate) fn publish_activation_with_retained_state(
        &self,
        plugin_id: &str,
        expected: &PluginActivation,
        next: Option<&PluginPackagePin>,
        evidence: codeagent_plugin_extension_management::PluginActivationMigration<'_>,
        manager: &PluginManagerService,
    ) -> Result<PluginActivation, ActivationError> {
        self.publish_runtime_selection(plugin_id, next, || {
            self.store.publish_activation_with_retained_state_if(
                plugin_id,
                expected,
                next,
                &self.trust,
                evidence,
                || manager.is_available().then_some(()),
            )
        })
    }
    /// 在持有服务实例锁后打开用户专用数据目录下的安装库。
    pub(crate) fn open(data_dir: &Path, trust: TrustedKeyRing) -> io::Result<Self> {
        Ok(Self::new(open_store(data_dir)?, trust))
    }

    /// 只接收受信任装配方提供的安装目录和当前信任根。
    pub fn new(store: PluginInstallationStore, trust: TrustedKeyRing) -> Self {
        Self {
            store: Arc::new(store),
            trust: Arc::new(trust),
            composition: Arc::default(),
            workers: Arc::default(),
            wasi_invocations: Arc::default(),
        }
    }

    pub(crate) fn load_verified(
        &self,
        plugin: &str,
        version: &str,
    ) -> Result<
        codeagent_plugin_extension_management::VerifiedPluginPackage,
        codeagent_plugin_extension_management::InstallationError,
    > {
        self.store.load_verified(plugin, version, &self.trust)
    }

    pub(crate) fn activation(
        &self,
        plugin_id: &str,
    ) -> Result<Option<PluginActivation>, ActivationError> {
        self.store.activation(plugin_id)
    }

    pub(crate) fn load_pinned(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
    ) -> Result<VerifiedPluginPackage, ActivationError> {
        self.store.load_pinned(plugin_id, pin, &self.trust)
    }

    pub(crate) fn initialize_worker_activation(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
        manager: &PluginManagerService,
    ) -> Result<PluginActivation, ActivationError> {
        self.store
            .initialize_worker_activation_if(plugin_id, pin, &self.trust, || {
                manager.is_available().then_some(())
            })
    }

    pub(crate) fn emergency_worker_baseline(
        &self,
        plugin_id: &str,
        pin: &PluginPackagePin,
    ) -> Result<Option<PluginManifest>, ActivationError> {
        self.store
            .emergency_worker_baseline(plugin_id, pin, &self.trust)
    }

    pub(crate) fn publish_recovered_activation<Permit>(
        &self,
        plugin_id: &str,
        expected: Option<&PluginActivation>,
        bootstrap: &PluginPackagePin,
        next: Option<&PluginPackagePin>,
        allow: impl FnOnce() -> Option<Permit>,
    ) -> Result<PluginActivation, ActivationError> {
        self.publish_runtime_selection(plugin_id, next, || {
            self.store.publish_activation_if(
                plugin_id,
                expected,
                Some(bootstrap),
                next,
                &self.trust,
                allow,
            )
        })
    }

    pub(crate) fn with_verified_activation<T>(
        &self,
        plugin_id: &str,
        inspect: impl FnOnce(Option<&PluginActivation>) -> T,
    ) -> Result<T, ActivationError> {
        self.store
            .with_verified_activation(plugin_id, &self.trust, inspect)
    }

    pub(crate) fn publish_activation_with_migration(
        &self,
        plugin_id: &str,
        expected: Option<&PluginActivation>,
        bootstrap: Option<&PluginPackagePin>,
        next: &PluginPackagePin,
        migration: PluginActivationMigration<'_>,
        manager: &PluginManagerService,
    ) -> Result<PluginActivation, ActivationError> {
        self.publish_runtime_selection(plugin_id, Some(next), || {
            self.store.publish_activation_with_migration_if(
                plugin_id,
                expected,
                bootstrap,
                next,
                &self.trust,
                migration,
                || manager.is_available().then_some(()),
            )
        })
    }
}

pub(crate) async fn list_plugins(
    State(state): State<ServerState>,
    headers: HeaderMap,
    inventory: Option<Extension<InstalledPluginInventory>>,
) -> Response {
    if !state.allows_read(&headers) {
        let status = StatusCode::UNAUTHORIZED;
        return (
            status,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            Json(
                ErrorResponse::new("permission_denied", "Bearer token required", false)
                    .with_status(status),
            ),
        )
            .into_response();
    }
    let body = if let Some(Extension(inventory)) = inventory {
        let list =
            tokio::task::spawn_blocking(move || inventory.store.list_verified(&inventory.trust))
                .await;
        let Ok(Ok(InstalledPluginList { verified, rejected })) = list else {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(ErrorResponse::new(
                    "unavailable",
                    "plugin inventory is unavailable",
                    true,
                )),
            )
                .into_response();
        };
        serde_json::json!({"configured": true, "verified": verified, "rejected": rejected})
    } else {
        serde_json::json!({"configured": false, "verified": [], "rejected": []})
    };
    ([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}
