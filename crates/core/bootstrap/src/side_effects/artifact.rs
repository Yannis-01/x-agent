use super::{files::ArtifactFiles, worker::WorkerArtifactDriver};
use crate::{InstalledPluginInventory, ServerState};
use authorization_and_approval_contracts::services::GatewaySource;
pub(crate) use codeagent_plugin_agent_runtime::v1::effects::ArtifactPlugin;
pub(super) use codeagent_plugin_agent_runtime::v1::effects::artifact::{PERMISSION, PLUGIN_ID};
use std::{collections::BTreeSet, fs::File, io, path::Path, sync::Arc};
pub use tool_execution_contracts::services::ArtifactGateway;
pub(crate) struct PreparedArtifactGateway {
    files: ArtifactFiles,
    permissions: BTreeSet<String>,
    instance_lock: Arc<File>,
}

impl PreparedArtifactGateway {
    pub(super) fn open(
        state: &ServerState,
        data_dir: &Path,
        instance_lock: Arc<File>,
    ) -> io::Result<Self> {
        let files = codeagent_plugin_session_management::storage::open_artifact_files(data_dir)?;
        let permissions = BTreeSet::from([PERMISSION.to_owned()]);
        state
            .lock_policy()
            .ok_or_else(|| io::Error::other("capability policy unavailable"))?
            .register_permissions(PLUGIN_ID, permissions.clone());
        Ok(Self {
            files,
            permissions,
            instance_lock,
        })
    }

    /// 复用预检时固定的目录和权限，启动提交前完成可能失败的策略注册。
    pub(crate) fn attach(
        self,
        state: ServerState,
        worker: Option<WorkerArtifactDriver>,
    ) -> io::Result<codeagent_plugin_agent_runtime::v1::effects::ArtifactPluginConfig> {
        if let Some(worker) = &worker {
            state
                .lock_policy()
                .ok_or_else(|| io::Error::other("capability policy unavailable"))?
                .register_permissions(worker.descriptor().plugin_id, self.permissions.clone());
        }
        Ok(
            codeagent_plugin_agent_runtime::v1::effects::ArtifactPluginConfig {
                expected_policy: state
                    .capability_gateway
                    .gateway_source()
                    .ok_or_else(|| io::Error::other("capability gateway is poisoned"))?,
                telemetry: state.tool_telemetry_handle(),
                files: self.files,
                permissions: self.permissions,
                worker: worker.map(|worker| {
                    Arc::new(worker) as Arc<dyn tool_execution_contracts::services::ArtifactWorker>
                }),
                instance_lock: self.instance_lock,
            },
        )
    }
}

pub(crate) trait ArtifactGatewayExt {
    fn settle_startup_effects(
        &self,
        state: &ServerState,
        data_dir: &Path,
        inventory: Option<&InstalledPluginInventory>,
    );
}
impl ArtifactGatewayExt for ArtifactGateway {
    fn settle_startup_effects(
        &self,
        state: &ServerState,
        data_dir: &Path,
        inventory: Option<&InstalledPluginInventory>,
    ) {
        let files = if let Some(files) = self.runtime_files() {
            files
        } else {
            // 配置停用只禁止新调用。既有副作用使用已核验目录，不创建新文件。
            if std::fs::symlink_metadata(data_dir.join("artifacts"))
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
            {
                return;
            }
            match codeagent_plugin_session_management::storage::open_existing_artifact_files(
                data_dir,
            ) {
                Ok(files) => files,
                Err(error) => {
                    tracing::warn!(kind = ?error.kind(), reason = "artifact_reconciliation_directory_unavailable", "effect reconciliation deferred");
                    return;
                }
            }
        };
        super::recovery::settle_confirmed_effects(
            state,
            &codeagent_plugin_agent_runtime::v1::effects::artifact::artifact_evidence(
                files.clone(),
            ),
        );
        if let Some(runtime) = self.current_evidence() {
            super::recovery::settle_confirmed_effects(state, runtime.as_ref());
        }
        if let Some(inventory) = inventory {
            super::historical_worker::settle(state, &files, inventory);
        }
    }
}
