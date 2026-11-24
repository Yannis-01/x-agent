//! 通过 Cordis 发布可信 Turn 原子提交端口，应用负责迁移计划与快照触发。

use super::{TurnPersistenceError, after_transition_snapshot, capture};
use crate::{ServerState, observability::turn_metrics};
use agent_app::TurnTransition;
use agent_contracts::{
    DurableTurnTransition, DurableTurnVersion, TurnControlCommand, TurnControlReceipt,
    TurnLifecycleError, TurnLifecycleErrorKind, TurnLifecycleStore,
};
use agent_storage_sqlite::StorageError;
use cordis_kernel::{
    ApplyContext, GenerationCancellation, InjectSpec, Plugin, ResourceError, Service,
};
use std::{convert::Infallible, sync::Arc};

#[cfg(test)]
#[path = "../../tests/unit/persistence/lifecycle/tests.rs"]
mod tests;

pub(crate) struct TurnLifecycleService {
    backend: Arc<dyn TurnLifecycleStore>,
    cancellation: GenerationCancellation,
}

impl Service for TurnLifecycleService {
    const NAME: &'static str = "codeagent.turns.lifecycle";
}

impl TurnLifecycleService {
    fn backend(&self) -> Result<&dyn TurnLifecycleStore, TurnLifecycleError> {
        if self.cancellation.is_cancelled() {
            return Err(TurnLifecycleError::new(TurnLifecycleErrorKind::Unavailable));
        }
        // 已进入事务的同步操作自行提交或回滚。代次关闭只拒绝新的调用。
        Ok(self.backend.as_ref())
    }
}

impl TurnLifecycleStore for TurnLifecycleService {
    fn pending_external_invocation(
        &self,
        turn_id: &str,
        version: i64,
    ) -> Result<bool, TurnLifecycleError> {
        self.backend()?
            .pending_external_invocation(turn_id, version)
    }

    fn find_control(
        &self,
        command: TurnControlCommand<'_>,
    ) -> Result<Option<TurnControlReceipt>, TurnLifecycleError> {
        self.backend()?.find_control(command)
    }

    fn commit_control(
        &self,
        command: TurnControlCommand<'_>,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
    ) -> Result<(), TurnLifecycleError> {
        self.backend()?
            .commit_control(command, transition, promotion)
    }

    fn commit_completion(
        &self,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
        output_json: Option<&str>,
    ) -> Result<(), TurnLifecycleError> {
        self.backend()?
            .commit_completion(transition, promotion, output_json)
    }

    fn commit_runtime_transition(
        &self,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
    ) -> Result<(), TurnLifecycleError> {
        self.backend()?
            .commit_runtime_transition(transition, promotion)
    }
}

pub(crate) struct TurnLifecyclePlugin;

impl Plugin for TurnLifecyclePlugin {
    type Config = Arc<dyn TurnLifecycleStore>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        TurnLifecycleService::NAME
    }

    fn prepare(&self, backend: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(backend)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: ApplyContext,
        backend: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(TurnLifecycleService {
            backend: backend.clone(),
            cancellation: context.cancellation(),
        }))?;
        Ok(())
    }
}

impl From<TurnLifecycleError> for TurnPersistenceError {
    fn from(error: TurnLifecycleError) -> Self {
        backend_storage_error(error).into()
    }
}

fn backend_storage_error(error: TurnLifecycleError) -> StorageError {
    let kind = error.kind();

    // SQLite 诊断沿用原始错误。替换后端的语义只取稳定类别，避免透出驱动详情。
    if let Some(original) = error
        .into_source()
        .and_then(|source| source.downcast::<StorageError>().ok())
    {
        return *original;
    }

    match kind {
        TurnLifecycleErrorKind::IdempotencyConflict => StorageError::DuplicateIdempotency,
        TurnLifecycleErrorKind::StateConflict => StorageError::TurnConflict,
        TurnLifecycleErrorKind::SessionRecoveryRequired => StorageError::SessionRecoveryRequired,
        TurnLifecycleErrorKind::WriteContention => StorageError::WriteContention,
        TurnLifecycleErrorKind::Unavailable => {
            StorageError::Recovery("Turn lifecycle service is unavailable".into())
        }
    }
}

pub(crate) fn has_pending_external_invocation(
    state: &ServerState,
    turn_id: &str,
    version: i64,
) -> Result<bool, StorageError> {
    match state.turn_lifecycle() {
        Some(backend) => backend
            .pending_external_invocation(turn_id, version)
            .map_err(backend_storage_error),
        None => Ok(false),
    }
}

pub(crate) fn retry_control(
    state: &ServerState,
    request: TurnControlCommand<'_>,
) -> Result<Option<TurnControlReceipt>, TurnPersistenceError> {
    let Some(backend) = state.turn_lifecycle() else {
        return Ok(None);
    };
    Ok(backend.find_control(request)?)
}

pub(crate) fn persist_control(
    state: &ServerState,
    request: TurnControlCommand<'_>,
    transition: &TurnTransition,
    promotion: Option<&TurnTransition>,
) -> Result<(), TurnPersistenceError> {
    let Some(backend) = state.turn_lifecycle() else {
        return Ok(());
    };
    backend.commit_control(
        request,
        durable_write(transition),
        promotion.map(durable_write),
    )?;
    // 已终态仍可创建控制回执，只有实际推进状态才统计终态。
    if transition.before.state != transition.after.state {
        turn_metrics::record_terminal(transition.after.state);
    }
    capture_snapshot(state, transition);
    Ok(())
}

pub(crate) fn persist_completion(
    state: &ServerState,
    transition: &TurnTransition,
    promotion: Option<&TurnTransition>,
    output_json: Option<&str>,
) -> Result<(), TurnPersistenceError> {
    let Some(backend) = state.turn_lifecycle() else {
        return Ok(());
    };
    backend.commit_completion(
        durable_write(transition),
        promotion.map(durable_write),
        output_json,
    )?;
    turn_metrics::record_terminal(transition.after.state);
    capture_snapshot(state, transition);
    Ok(())
}

pub(crate) fn persist_runtime_turn_state(
    state: &ServerState,
    transition: &TurnTransition,
    promotion: Option<&TurnTransition>,
) -> Result<(), TurnPersistenceError> {
    let Some(backend) = state.turn_lifecycle() else {
        return Ok(());
    };
    backend.commit_runtime_transition(durable_write(transition), promotion.map(durable_write))?;
    turn_metrics::record_terminal(transition.after.state);
    capture_snapshot(state, transition);
    Ok(())
}

fn capture_snapshot(state: &ServerState, transition: &TurnTransition) {
    if let Some(store) = state.storage.as_ref() {
        capture(after_transition_snapshot(store, transition));
    }
}

pub(crate) fn durable_write(transition: &TurnTransition) -> DurableTurnTransition<'_> {
    DurableTurnTransition {
        turn_id: transition.before.turn_id.as_str(),
        session_id: transition.before.session_id.as_str(),
        before: DurableTurnVersion {
            state: transition.before.state,
            version: transition.before.state_version,
        },
        after: DurableTurnVersion {
            state: transition.after.state,
            version: transition.after.state_version,
        },
    }
}
