//! 人工维护的原生入口。持久阶段由 SQLite 决定，写接纳和调度在进程内收束。

use super::access::detached_writes::{DetachedWritePermit, WriteEpoch};
use super::backup_status::BackupStatus;
use super::snapshot_worker::SnapshotCaptureService;
use super::startup_resources::StartupSettlement;
use super::{
    ReasonCode, StatusFile, access::detached_writes::DetachedWrites, manual_health, report_status,
    shutdown,
};
use crate::scheduler::MaintenanceDispatch;
use agent_storage_sqlite::{
    OperatorMaintenanceAction as Action, OperatorMaintenanceCommand,
    OperatorMaintenancePhase as Phase, OperatorMaintenanceState as State, SnapshotTrigger,
    SqliteStore, StorageError,
};
use cordis_kernel::GenerationCancellation;
use serde::Deserialize;
use std::{fs::File, io, path::PathBuf, sync::Arc};
use subtle::ConstantTimeEq;
use tokio::sync::{Mutex, OwnedMutexGuard};

mod confirmation;
mod exit_health;
pub(super) use exit_health::verify_store_and_backups;
mod http;
mod native;
#[cfg(test)]
#[path = "../../tests/unit/service/operator_maintenance/tests.rs"]
mod tests;
use confirmation::Confirmations;
pub(super) use http::{is_route, routes};
pub(super) use native::ControlPlugin;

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

#[derive(Clone)]
pub(crate) struct Control {
    store: SqliteStore,
    snapshots: Arc<SnapshotCaptureService>,
    config: Arc<ControlConfig>,
    confirmations: Arc<Confirmations>,
    operations: Arc<Mutex<()>>,
    activity: DetachedWrites,
    generation: GenerationCancellation,
}

pub(super) struct ControlConfig {
    pub(super) business: DetachedWrites,
    pub(super) background: DetachedWrites,
    pub(super) dispatch: Option<MaintenanceDispatch>,
    pub(super) health: manual_health::Context,
    pub(super) data_dir: PathBuf,
    pub(super) backup_status: BackupStatus,
    pub(super) startup_settlement: Option<StartupSettlement>,
}

/// 维护期的特权写保持排他资格，直到其事务及回执都完成。
pub(crate) struct MaintenancePermit {
    _exclusive: OwnedMutexGuard<()>,
    _activity: DetachedWritePermit,
}

/// 在读取可信原生请求正文前固定当前维护接纳代次。
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct MaintenanceWrite(pub(super) WriteEpoch);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Command {
    request_id: String,
    idempotency_key: String,
    expected_revision: u64,
    confirmation_token: Option<String>,
}

#[derive(Clone, Copy, Debug)]
enum Failure {
    Conflict,
    Unavailable,
    DrainIncomplete,
}

impl From<StorageError> for Failure {
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::Conflict(_) => Self::Conflict,
            _ => Self::Unavailable,
        }
    }
}

impl Control {
    fn admit(&self) -> Result<DetachedWritePermit, Failure> {
        if self.generation.is_cancelled() {
            return Err(Failure::Unavailable);
        }
        let permit = self.activity.admit().ok_or(Failure::Unavailable)?;
        (!self.generation.is_cancelled())
            .then_some(permit)
            .ok_or(Failure::Unavailable)
    }

    async fn read<T: Send + 'static>(
        &self,
        operation: impl FnOnce(SqliteStore) -> Result<T, Failure> + Send + 'static,
    ) -> Result<T, Failure> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || operation(store))
            .await
            .map_err(|_| Failure::Unavailable)?
    }

    async fn status(&self) -> Result<State, Failure> {
        let activity = self.admit()?;
        self.read(move |store| {
            let _activity = activity;
            Ok(store.operator_maintenance_state()?)
        })
        .await
    }

    async fn preview(&self, action: Action, command: Command) -> Result<(String, u64), Failure> {
        let activity = self.admit()?;
        let confirmations = self.confirmations.clone();
        self.read(move |store| {
            let _activity = activity;
            if store.operator_maintenance_request_id_used(&command.request_id)?
                || store
                    .operator_maintenance_receipt(&command.idempotency_key)?
                    .is_some()
            {
                return Err(Failure::Conflict);
            }
            require_transition(
                store.operator_maintenance_state()?,
                action,
                command.expected_revision,
            )?;
            confirmations.prepare(action, &command)
        })
        .await
    }

    /// 已接纳的协调操作继续依据持久状态推进，不重复领取新代次许可。
    async fn current_state(&self) -> Result<State, Failure> {
        self.read(|store| Ok(store.operator_maintenance_state()?))
            .await
    }

    /// 特权维护写与退出互斥。旧代次正文及未排空阶段无法取得许可。
    pub(crate) async fn guard_write(&self, marker: MaintenanceWrite) -> Option<MaintenancePermit> {
        let permit = MaintenancePermit {
            _activity: self.admit().ok()?,
            _exclusive: self.operations.clone().try_lock_owned().ok()?,
        };
        if self.config.business.paused_epoch() != Some(marker.0) {
            return None;
        }
        self.read(move |store| {
            let state = store.operator_maintenance_state()?;
            Ok(
                (state.phase == Phase::Maintenance && store.runtime_fault().is_none())
                    .then_some(permit),
            )
        })
        .await
        .ok()
        .flatten()
    }

    async fn apply(
        &self,
        _activity: DetachedWritePermit,
        action: Action,
        command: Command,
        digest: String,
    ) -> Result<State, Failure> {
        let _operation = self
            .operations
            .try_lock()
            .map_err(|_| Failure::Unavailable)?;
        let key = command.idempotency_key.clone();
        if let Some(receipt) = self
            .read(move |store| Ok(store.operator_maintenance_receipt(&key)?))
            .await?
        {
            if receipt.request_id != command.request_id
                || receipt.action != action
                || receipt.expected_revision != command.expected_revision
                || !bool::from(receipt.token_digest.as_bytes().ct_eq(digest.as_bytes()))
            {
                return Err(Failure::Conflict);
            }
            if receipt.state == self.current_state().await? {
                return match receipt.state.phase {
                    Phase::Draining => self.finish_enter(receipt.state).await,
                    Phase::Ready => self.resume(receipt.state).await,
                    Phase::Maintenance => Ok(receipt.state),
                };
            }
            if receipt.state.phase == Phase::Draining {
                return Err(Failure::Conflict);
            }
            return Ok(receipt.state);
        }
        self.confirmations.verify(action, &command, &digest)?;
        let current = self.current_state().await?;
        require_transition(current, action, command.expected_revision)?;
        if self.store.runtime_fault().is_some() {
            return Err(Failure::Unavailable);
        }

        match action {
            Action::Enter => self.pause_admission(),
            Action::Exit => {
                let lease = self
                    .config
                    .health
                    .reserve_exit_checks()
                    .ok_or(Failure::Unavailable)?;
                if !self.config.health.ready_to_exit_maintenance(&lease).await {
                    return Err(Failure::Unavailable);
                }
                exit_health::verify(
                    self.store.clone(),
                    self.config.data_dir.join("backups"),
                    self.config.backup_status.clone(),
                    lease,
                )
                .await?
            }
        }
        let key = command.idempotency_key.clone();
        let state = self
            .read(move |store| {
                Ok(
                    store.begin_operator_maintenance(OperatorMaintenanceCommand {
                        request_id: &command.request_id,
                        idempotency_key: &command.idempotency_key,
                        expected_revision: command.expected_revision,
                        action,
                        token_digest: &digest,
                    })?,
                )
            })
            .await;
        let state = match state {
            Ok(state) => state,
            Err(error) => {
                // 写入结果不确定时保持停写。只有主库明确仍处于原 Ready 才恢复接纳。
                if action == Action::Enter
                    && current.phase == Phase::Ready
                    && self
                        .current_state()
                        .await
                        .is_ok_and(|saved| saved == current)
                    && self.store.runtime_fault().is_none()
                {
                    self.resume_admission();
                }
                return Err(error);
            }
        };
        self.confirmations.remove(&key);
        match action {
            Action::Enter => self.finish_enter(state).await,
            Action::Exit => self.resume(state).await,
        }
    }

    async fn finish_enter(&self, state: State) -> Result<State, Failure> {
        self.pause_admission();
        let drained = self
            .config
            .dispatch
            .as_ref()
            .map(MaintenanceDispatch::begin_drain)
            .transpose()
            .map_err(|_| Failure::Unavailable)?;
        self.publish_status(ReasonCode::OperatorMaintenance).await;
        tokio::join!(
            self.config.business.wait_for_idle(),
            self.config.background.wait_for_idle()
        );
        if let Some(drained) = drained {
            drained
                .await
                .map_err(|_| Failure::Unavailable)?
                .map_err(|_| Failure::DrainIncomplete)?;
        }
        let store = self.store.clone();
        let snapshots = self.snapshots.clone();
        // 快照具有维护代次，过程中断可用同一代次重试。
        let revision = state.revision;
        tokio::task::spawn_blocking(move || {
            shutdown::capture_snapshots(
                &store,
                snapshots.as_ref(),
                &format!("maintenance:{revision}"),
                SnapshotTrigger::Maintenance,
            )?;
            store
                .complete_operator_maintenance(revision)
                .map_err(io::Error::other)
        })
        .await
        .map_err(|_| Failure::Unavailable)?
        .map_err(|_| Failure::Unavailable)
    }

    async fn resume(&self, state: State) -> Result<State, Failure> {
        // 重启后留下的持久认领先对账，原队列仍保持暂停。
        if let Some(settlement) = &self.config.startup_settlement {
            settlement.run().await.map_err(|_| Failure::Unavailable)?;
        }
        if self.store.runtime_fault().is_some() {
            return Err(Failure::Unavailable);
        }
        if let Some(dispatch) = &self.config.dispatch {
            dispatch.resume().await.map_err(|_| Failure::Unavailable)?;
        }
        if self.store.runtime_fault().is_some() {
            return Err(Failure::Unavailable);
        }
        self.resume_admission();
        self.publish_status(ReasonCode::OperatorMaintenanceCompleted)
            .await;
        Ok(state)
    }

    fn pause_admission(&self) {
        self.config.business.pause();
        self.config.background.pause();
    }

    fn resume_admission(&self) {
        self.config.background.resume();
        self.config.business.resume();
    }

    async fn publish_status(&self, reason: ReasonCode) {
        let directory = self.config.data_dir.clone();
        let store = self.store.clone();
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
}

fn require_transition(state: State, action: Action, expected: u64) -> Result<(), Failure> {
    if state.revision != expected
        || !matches!(
            (action, state.phase),
            (Action::Enter, Phase::Ready | Phase::Draining) | (Action::Exit, Phase::Maintenance)
        )
    {
        return Err(Failure::Conflict);
    }
    Ok(())
}
