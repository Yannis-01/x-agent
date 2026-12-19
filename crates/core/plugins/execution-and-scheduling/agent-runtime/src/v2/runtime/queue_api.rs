//! 组合视图、撤销及单目标取消，统一使用会话串行权。
use super::*;
use core_runtime_services::http_server::RequestPrincipal;
use session_state_contracts::{
    RuntimeCancelPromptResult, RuntimeQueueApi, RuntimeStatusView, SessionStateApi,
    SessionStateService, StateError, StateResult,
};

/// 当前代次控制器的附加服务。
pub(crate) struct QueueControl<F: LoopFactory + 'static>(
    /// 与主服务共用注册表。
    pub Arc<AgentRuntimeController<F>>,
)
where
    F::Handle: 'static;

/// 服务错误在 Runtime 边界映射到现有错误枚举。
pub(super) fn state_error(error: StateError) -> AgentError {
    match error {
        StateError::QueueFull => AgentError::QueueFull,
        StateError::InvalidInput | StateError::Forbidden => AgentError::InvalidInput,
        StateError::Closing => AgentError::Closing,
        StateError::NotFound => AgentError::NotFound,
        _ => AgentError::SessionUnavailable,
    }
}

/// 只在同步调用期间持有本代次服务引用。
pub(super) fn call<T>(
    ctx: &PluginRunContext,
    f: impl FnOnce(&dyn SessionStateApi) -> StateResult<T>,
) -> Result<T, AgentError> {
    ctx.get::<SessionStateService>()
        .map_err(|_| AgentError::SessionUnavailable)?
        .call(|service, _| f(service.api.as_ref()))
        .map_err(|_| AgentError::SessionUnavailable)?
        .map_err(state_error)
}

impl<F: LoopFactory + 'static> AgentRuntimeController<F>
where
    F::Handle: 'static,
{
    /// 即使没有在册实例，也要与首项发布及领取串行。
    pub(super) fn serialized<T>(
        &self,
        sid: &SessionId,
        op: impl FnOnce(Option<Arc<AgentInstance<F::Handle>>>) -> Result<T, AgentError>,
    ) -> Result<T, AgentError> {
        let directory = self.directory();
        let serial = directory.lock().unwrap().serial(sid);
        let _guard = serial.lock().unwrap();
        let instance = directory.lock().unwrap().entries.get(sid).cloned();
        op(instance)
    }
}

impl<F: LoopFactory + 'static> RuntimeQueueApi for QueueControl<F>
where
    F::Handle: 'static,
{
    /// 从一次串行读取生成状态正文和响应头。
    fn runtime_status(&self, sid: &SessionId) -> Result<RuntimeStatusView, AgentError> {
        self.0.serialized(sid, |instance| {
            let status = call(&self.0.ctx, |api| api.get_status(sid))?.status;
            let active_run = instance.and_then(|instance| {
                instance
                    .state
                    .lock()
                    .unwrap()
                    .active_run
                    .as_ref()
                    .map(|run| run.run_id.clone())
            });
            Ok(RuntimeStatusView { status, active_run })
        })
    }

    /// 先处理 Runtime 本地缓冲，再由 Controller 回退到 State 删除 Pending 项。
    fn cancel_unconfirmed_prompt(
        &self,
        sid: &SessionId,
        id: &str,
        principal: &str,
    ) -> Result<RuntimeCancelPromptResult, AgentError> {
        self.0.cancel_unconfirmed_prompt(sid, id, principal)
    }

    /// 只结算由 State 明确确认撤销的编号。
    fn settle_removed_prompt(&self, sid: &SessionId, id: &str) -> Result<(), AgentError> {
        self.0.serialized(sid, |instance| {
            let instance = instance.ok_or(AgentError::NotFound)?;
            self.0.settle_removed_prompt_locked(&instance, sid, id)
        })
    }
}

impl<F: LoopFactory + 'static> AgentRuntimeController<F>
where
    F::Handle: 'static,
{
    /// 先处理 Runtime 本地缓冲，再由 Controller 回退到 State 删除 Pending 项。
    pub fn cancel_unconfirmed_prompt(
        &self,
        sid: &SessionId,
        id: &str,
        principal: &str,
    ) -> Result<RuntimeCancelPromptResult, AgentError> {
        self.serialized(sid, |instance| {
            let Some(instance) = instance else {
                return Ok(RuntimeCancelPromptResult::NotFound);
            };

            let (local, first_unconfirmed, consumed) = {
                let mut state = instance.state.lock().unwrap();
                let local = state.steer.remove_for(id, principal);
                let first_unconfirmed = state
                    .active_run
                    .as_ref()
                    .is_some_and(|run| {
                        run.first_work
                            .as_ref()
                            .is_some_and(|token| {
                                token.work_id() == id
                                    && !run.first_written
                                    && runtime_principal_key(&run.principal) == principal
                            })
                    });
                let consumed = state.active_run.as_ref().is_some_and(|run| {
                    runtime_principal_key(&run.principal) == principal
                        && run
                            .consumed_steers
                            .iter()
                            .any(|submission| submission.as_str() == id)
                });
                (local, first_unconfirmed, consumed)
            };

            if let Some(mut input) = local {
                if let Err(error) = instance.finish_token(&mut input.work_token, false) {
                    instance.state.lock().unwrap().steer.restore(vec![input]);
                    return Err(error);
                }
                self.settle_removed_prompt_locked(&instance, sid, id)?;
                return Ok(RuntimeCancelPromptResult::Removed);
            }

            if first_unconfirmed {
                if let Some(run) = instance.state.lock().unwrap().active_run.as_ref() {
                    run.cancellation_token.cancel();
                }
                return Ok(RuntimeCancelPromptResult::Removed);
            }

            Ok(if consumed {
                RuntimeCancelPromptResult::Consumed
            } else {
                RuntimeCancelPromptResult::NotFound
            })
        })
    }

    /// 在已持有会话串行权时登记撤回输入的终态。
    fn settle_removed_prompt_locked(
        &self,
        instance: &Arc<AgentInstance<F::Handle>>,
        sid: &SessionId,
        id: &str,
    ) -> Result<(), AgentError> {
        let submission_id = SubmissionId::new(id.to_owned());
        if !instance
            .state
            .lock()
            .unwrap()
            .report_waiters
            .contains_key(&submission_id)
        {
            return Ok(());
        }
        recovery::checkpoint(
            &instance.ctx,
            sid,
            &submission_id,
            None,
            RecoveryPhase::Cancelled,
        )?;
        instance.record_settlement(
            &mut instance.state.lock().unwrap(),
            SubmissionReport {
                submission_id,
                run_id: None,
                outcome: SubmissionOutcome::CancelledBeforeStart,
                abort_requested: false,
                errors: vec![],
            },
        );
        Ok(())
    }
}

/// 把 Runtime 内部主体映射为 State 队列使用的稳定键。
fn runtime_principal_key(principal: &Option<RequestPrincipal>) -> String {
    match principal {
        Some(RequestPrincipal::Device { owner_id }) => format!("device:{owner_id}"),
        _ => "launcher".into(),
    }
}
