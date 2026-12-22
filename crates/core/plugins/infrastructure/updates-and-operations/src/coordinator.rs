//! 人工维护状态机；持久事务与宿主健康检查通过公共端口组合。
use agent_runtime_activity::{DetachedWritePermit, DetachedWrites};
use agent_runtime_contracts::maintenance::{
    MaintenanceStore, OperatorMaintenanceAction as Action, OperatorMaintenanceCommand,
    OperatorMaintenancePhase as Phase, OperatorMaintenanceState as State,
};
use context_management_contracts::services::SnapshotCaptureService;
use cordis_plugin_sdk::GenerationCancellation;
use core_runtime_services::maintenance::{
    MaintenanceCommand as Command, MaintenanceFailure as Failure,
};
use core_runtime_services::maintenance::{
    MaintenanceConfig, MaintenancePermit, MaintenanceStatus, MaintenanceStoreService,
    MaintenanceWrite,
};
use std::{io, sync::Arc};
use subtle::ConstantTimeEq;
use tokio::sync::{Mutex, OwnedMutexGuard};
mod confirmation;
use confirmation::Confirmations;
#[derive(Clone)]
pub(crate) struct ManagedControl {
    pub(crate) store: Arc<MaintenanceStoreService>,
    pub(crate) snapshots: Arc<SnapshotCaptureService>,
    pub(crate) config: Arc<MaintenanceConfig>,
    pub(crate) confirmations: Arc<Confirmations>,
    pub(crate) operations: Arc<Mutex<()>>,
    pub(crate) activity: DetachedWrites,
    pub(crate) generation: GenerationCancellation,
}

/// 维护期的特权写保持排他资格，直到其事务及回执都完成。
struct OwnedMaintenancePermit {
    _exclusive: OwnedMutexGuard<()>,
    _activity: DetachedWritePermit,
}

impl ManagedControl {
    pub(crate) fn admit(&self) -> Result<DetachedWritePermit, Failure> {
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
        operation: impl FnOnce(Arc<MaintenanceStoreService>) -> Result<T, Failure> + Send + 'static,
    ) -> Result<T, Failure> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || operation(store))
            .await
            .map_err(|_| Failure::Unavailable)?
    }

    pub(crate) async fn status(&self) -> Result<State, Failure> {
        let activity = self.admit()?;
        self.read(move |store| {
            let _activity = activity;
            Ok(store.operator_maintenance_state()?)
        })
        .await
    }

    pub(crate) async fn preview(
        &self,
        action: Action,
        command: Command,
    ) -> Result<(String, u64), Failure> {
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
        let permit = OwnedMaintenancePermit {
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
                    .then_some(MaintenancePermit::new(permit)),
            )
        })
        .await
        .ok()
        .flatten()
    }

    pub(crate) async fn apply(
        &self,
        activity: DetachedWritePermit,
        action: Action,
        command: Command,
        digest: String,
    ) -> Result<State, Failure> {
        if !activity.belongs_to(&self.activity) {
            return Err(Failure::Unavailable);
        }
        // The accepted operation owns its permit and exclusive lock even when
        // its HTTP waiter disappears while a blocking transaction is running.
        let control = self.clone();
        tokio::spawn(async move { control.apply_owned(activity, action, command, digest).await })
            .await
            .map_err(|_| Failure::Unavailable)?
    }

    async fn apply_owned(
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
                self.config.environment.check_exit().await?;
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
        let drained = self.config.environment.begin_drain()?;
        self.publish_status(MaintenanceStatus::Entered).await;
        tokio::join!(
            self.config.business.wait_for_idle(),
            self.config.background.wait_for_idle()
        );
        if let Some(drained) = drained {
            drained.await?;
        }
        let store = self.store.clone();
        let snapshots = self.snapshots.clone();
        // 快照具有维护代次，过程中断可用同一代次重试。
        let revision = state.revision;
        let schema = self.config.snapshot_schema.clone();
        tokio::task::spawn_blocking(move || {
            capture_snapshots(
                store.as_ref(),
                snapshots.as_ref(),
                &format!("maintenance:{revision}"),
                &schema,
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
        self.config.environment.settle_startup().await?;
        if self.store.runtime_fault().is_some() {
            return Err(Failure::Unavailable);
        }
        self.config.environment.resume_dispatch().await?;
        if self.store.runtime_fault().is_some() {
            return Err(Failure::Unavailable);
        }
        self.resume_admission();
        self.publish_status(MaintenanceStatus::Completed).await;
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

    async fn publish_status(&self, reason: MaintenanceStatus) {
        self.config.environment.publish_status(reason).await;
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

fn capture_snapshots(
    store: &dyn MaintenanceStore,
    capture: &dyn context_management_contracts::SnapshotCapture,
    prefix: &str,
    schema: &str,
) -> io::Result<()> {
    let now = store.current_utc_timestamp().map_err(io::Error::other)?;
    let mut first_error = None;
    for session in store.list_session_ids().map_err(io::Error::other)? {
        let result = (|| {
            let head = store
                .event_head(&session)
                .map_err(io::Error::other)?
                .unwrap_or_default();
            let snapshot_id = format!("{prefix}:{session}:{head}");
            capture
                .capture(context_management_contracts::SnapshotCaptureRequest {
                    session_id: &session,
                    snapshot_id: &snapshot_id,
                    schema_version: schema,
                    trigger: context_management_contracts::SnapshotTrigger::Maintenance,
                    created_at: &now,
                })
                .map_err(io::Error::other)?;
            Ok::<_, io::Error>(())
        })();
        if let Err(error) = result {
            agent_telemetry::event!(Warn, "final session snapshot failed");
            tracing::warn!(%error, "final session snapshot failed");
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}
