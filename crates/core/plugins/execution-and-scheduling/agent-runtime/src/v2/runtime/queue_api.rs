//! 组合视图、撤销及单目标取消，统一使用会话串行权。
use super::*;
use core_runtime_services::http_server::RequestPrincipal;
use session_state_contracts::{SessionStateApi, SessionStateService, StateError, StateResult};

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

/// 把 Runtime 内部主体映射为 State 队列使用的稳定键。
pub(super) fn runtime_principal_key(principal: &Option<RequestPrincipal>) -> String {
    match principal {
        Some(RequestPrincipal::Device { owner_id }) => format!("device:{owner_id}"),
        _ => "launcher".into(),
    }
}
