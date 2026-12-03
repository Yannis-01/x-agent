use crate::side_effects::artifact::ArtifactGatewayExt;
// 持有实例锁时准备启动资源，并在提交后对账。

use super::{LocalService, ReasonCode, recover_attachment_gc, report_status};
use crate::{
    ArtifactGateway, InstalledPluginInventory, ServerState,
    side_effects::{ArtifactPlugin, PreparedArtifactGateway, prepare_artifacts},
};
use codeagent_plugin_session_management::storage::SqliteStore;
use std::{
    fs::File,
    io,
    path::PathBuf,
    sync::{Arc, OnceLock},
};

/// 正常启动立即执行，人工维护下的启动保留到退出时再完成。
#[derive(Clone)]
pub(super) struct StartupSettlement {
    store: SqliteStore,
    state: ServerState,
    data_dir: PathBuf,
    gateway: ArtifactGateway,
    inventory: Option<InstalledPluginInventory>,
    instance_lock: Arc<File>,
    completed: Arc<OnceLock<()>>,
}

impl StartupSettlement {
    pub(super) async fn run(&self) -> io::Result<()> {
        if self.completed.get().is_some() {
            return Ok(());
        }
        let settlement = self.clone();
        tokio::task::spawn_blocking(move || {
            // 执行及一次性标记都保留在阻塞任务中，调用方断开不会安排重复对账。
            let _guard = &settlement.instance_lock;
            settlement.completed.get_or_init(|| {
                recover_attachment_gc(&settlement.store);
                // 已确认副作用可能接替队首。单条失败仍由原对账流程留在 Reconcile。
                settlement.gateway.settle_startup_effects(
                    &settlement.state,
                    &settlement.data_dir,
                    settlement.inventory.as_ref(),
                );
            });
        })
        .await
        .map_err(io::Error::other)
    }
}

impl LocalService {
    pub(super) async fn prepare_artifacts(&self) -> io::Result<Option<PreparedArtifactGateway>> {
        if self.maintenance || !self.runtime_profile.artifact_tool_enabled {
            return Ok(None);
        }
        let data_dir = self.data_dir.clone();
        let state = self.state.clone();
        let lock = self.instance_lock.clone();
        tokio::task::spawn_blocking(move || prepare_artifacts(&state, &data_dir, lock))
            .await
            .map_err(io::Error::other)?
            .map(Some)
    }

    pub(super) async fn activate_prepared_runtime(
        &mut self,
        artifacts: Option<PreparedArtifactGateway>,
    ) -> io::Result<()> {
        if self.maintenance {
            if let Some(admin) = self.plugin_admin.take() {
                admin.stop().await?;
            }
            if let Some(worker) = self.installed_worker.take() {
                worker.stop().await?;
            }
        } else if let Some(artifacts) = artifacts {
            let state = self.state.clone();
            let worker = self.verified_worker_executor();
            let config = tokio::task::spawn_blocking(move || artifacts.attach(state, worker))
                .await
                .map_err(io::Error::other)??;
            self.artifact_gateway = self
                .runtime
                .mount_service::<_, ArtifactGateway>(ArtifactPlugin, config)
                .await?
                .as_ref()
                .clone();
        }
        Ok(())
    }

    pub(super) fn startup_settlement(&self) -> Option<StartupSettlement> {
        if self.maintenance {
            return None;
        }
        Some(StartupSettlement {
            store: self.state.storage.clone()?,
            state: self.state.clone(),
            data_dir: self.data_dir.clone(),
            gateway: self.artifact_gateway.clone(),
            inventory: self.plugin_inventory.clone(),
            instance_lock: self.instance_lock.clone(),
            completed: Arc::default(),
        })
    }

    pub(super) async fn abort_startup(&mut self, reason: ReasonCode) {
        if let Some(admin) = self.plugin_admin.take()
            && let Err(error) = admin.stop().await
        {
            tracing::warn!(kind = ?error.kind(), "failed to release startup Worker administration");
        }
        if let Some(worker) = self.installed_worker.take()
            && let Err(error) = worker.stop().await
        {
            tracing::warn!(kind = ?error.kind(), "failed to release startup Worker");
        }
        if let Some(platform_login) = self.platform_login.take() {
            let _ = platform_login.close().await;
        }
        let _ = self.runtime.shutdown().await;
        report_status(&self.status_file, reason);
    }
}
