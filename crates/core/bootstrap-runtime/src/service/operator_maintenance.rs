//! 人工维护的原生入口。持久阶段由 SQLite 决定，写接纳和调度在进程内收束。

use super::backup_status::BackupStatus;
use super::startup_resources::StartupSettlement;
use super::{
    ReasonCode, StatusFile, access::detached_writes::DetachedWrites, manual_health, report_status,
};
use crate::scheduler::MaintenanceDispatch;
use codeagent_plugin_session_management::storage::{
    OperatorMaintenanceAction as Action, OperatorMaintenancePhase as Phase,
    OperatorMaintenanceState as State, SqliteStore,
};
use futures_util::FutureExt;
use std::{fs::File, io, path::PathBuf, sync::Arc};

mod exit_health;
pub(super) use exit_health::verify_store_and_backups;
mod http;
#[cfg(test)]
#[path = "../../tests/unit/service/operator_maintenance/tests.rs"]
mod tests;
pub(super) use codeagent_plugin_updates_and_operations::ControlPlugin;
pub(super) use http::{is_route, routes};

pub(super) async fn startup_state(
    store: Option<SqliteStore>,
    lease: Arc<File>,
) -> io::Result<Option<State>> {
    let Some(store) = store else {
        return Ok(None);
    };
    tokio::task::spawn_blocking(move || {
        let _lease = lease;
        store
            .operator_maintenance_state()
            .map(Some)
            .map_err(io::Error::other)
    })
    .await
    .map_err(io::Error::other)?
}

pub(crate) use core_runtime_services::maintenance::{
    MaintenanceCommand as Command, MaintenanceControl as Control, MaintenanceFailure as Failure,
    MaintenanceWrite,
};
pub(super) struct ControlConfig {
    pub(super) store: SqliteStore,
    pub(super) business: DetachedWrites,
    pub(super) background: DetachedWrites,
    pub(super) dispatch: Option<MaintenanceDispatch>,
    pub(super) health: manual_health::Context,
    pub(super) data_dir: PathBuf,
    pub(super) backup_status: BackupStatus,
    pub(super) startup_settlement: Option<StartupSettlement>,
}
impl From<ControlConfig> for core_runtime_services::maintenance::MaintenanceConfig {
    fn from(config: ControlConfig) -> Self {
        let business = config.business.clone();
        let background = config.background.clone();
        Self {
            business,
            background,
            environment: Arc::new(NativeEnvironment(config)),
            snapshot_schema: crate::persistence::SNAPSHOT_SCHEMA_VERSION.into(),
        }
    }
}
struct NativeEnvironment(ControlConfig);
impl core_runtime_services::maintenance::MaintenanceEnvironment for NativeEnvironment {
    fn begin_drain(
        &self,
    ) -> Result<Option<core_runtime_services::maintenance::MaintenanceDrain>, Failure> {
        self.0
            .dispatch
            .as_ref()
            .map(|dispatch| {
                dispatch.begin_drain().map(|drained| {
                    async move {
                        drained
                            .await
                            .map_err(|_| Failure::Unavailable)?
                            .map_err(|_| Failure::DrainIncomplete)
                    }
                    .boxed()
                })
            })
            .transpose()
            .map_err(|_| Failure::Unavailable)
    }
    fn resume_dispatch(&self) -> futures_util::future::BoxFuture<'_, Result<(), Failure>> {
        async {
            if let Some(dispatch) = &self.0.dispatch {
                dispatch.resume().await.map_err(|_| Failure::Unavailable)?;
            }
            Ok(())
        }
        .boxed()
    }
    fn settle_startup(&self) -> futures_util::future::BoxFuture<'_, Result<(), Failure>> {
        async {
            if let Some(settlement) = &self.0.startup_settlement {
                settlement.run().await.map_err(|_| Failure::Unavailable)?;
            }
            Ok(())
        }
        .boxed()
    }
    fn check_exit(&self) -> futures_util::future::BoxFuture<'_, Result<(), Failure>> {
        async {
            let lease = self
                .0
                .health
                .reserve_exit_checks()
                .ok_or(Failure::Unavailable)?;
            if !self.0.health.ready_to_exit_maintenance(&lease).await {
                return Err(Failure::Unavailable);
            }
            exit_health::verify(
                self.0.store.clone(),
                self.0.data_dir.join("backups"),
                self.0.backup_status.clone(),
                lease,
            )
            .await
        }
        .boxed()
    }
    fn publish_status(
        &self,
        status: core_runtime_services::maintenance::MaintenanceStatus,
    ) -> futures_util::future::BoxFuture<'_, ()> {
        async move {
            let directory = self.0.data_dir.clone();
            let store = self.0.store.clone();
            let reason = match status {
                core_runtime_services::maintenance::MaintenanceStatus::Entered => {
                    ReasonCode::OperatorMaintenance
                }
                core_runtime_services::maintenance::MaintenanceStatus::Completed => {
                    ReasonCode::OperatorMaintenanceCompleted
                }
            };
            let _ = tokio::task::spawn_blocking(move || {
                let status = StatusFile::new(&directory);
                if store.runtime_fault().is_none() {
                    report_status(&status, reason);
                }
                if store.runtime_fault().is_some() {
                    report_status(&status, ReasonCode::RuntimeStorageFault);
                }
            })
            .await;
        }
        .boxed()
    }
}

#[cfg(test)]
use agent_runtime_contracts::maintenance::OperatorMaintenanceCommand;
