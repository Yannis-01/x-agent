//! `Subagent` 端口的对象安全与桩行为。
//!
//! 协同层把子代理端口当作 `Arc<dyn Subagent>` 放进服务槽，因此端口的每个方法都
//! 必须是对象安全形式：`BoxFuture` 返回值、借用参数带生命周期、`Self` 不出现在
//! 参数或返回类型里。这里用一个只实现、不做真实派发的桩把这条约束钉住，同时确认
//! 桩能按契约返回同步派发结果与结构化错误。

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::subagent::{
    BoxFuture, CallerContext, DispatchInput, DispatchResult, RecoveryCandidate,
    RecoveryPipelineResult, ResumeResult, Subagent, SubagentMessageResult, SubagentResult,
    SubagentTask, SyncResult, TerminateResult,
};
use core_contracts::{AgentId, SessionId};
use std::sync::Arc;

/// 只满足端口形状的桩：派发返回同步结果，其余方法明确报告桩未实现。
///
/// 它不保存任何状态，因此可以用来验证端口的对象安全与调用形状，不涉及派发路由、
/// 门控或运行时行为。
struct Stub;

impl Stub {
    /// 桩对未实现方法的统一错误，载荷说明这是桩而不是真实实现。
    fn unimplemented() -> AgentCoordinationError {
        AgentCoordinationError::Internal {
            detail: "stub".into(),
        }
    }
}

impl Subagent for Stub {
    fn dispatch<'a>(
        &'a self,
        _input: DispatchInput,
        caller: CallerContext,
    ) -> BoxFuture<'a, Result<DispatchResult, AgentCoordinationError>> {
        Box::pin(async move {
            Ok(DispatchResult::Sync(SyncResult {
                content: Some(caller.agent_id.to_string()),
                ..Default::default()
            }))
        })
    }

    fn terminate<'a>(
        &'a self,
        _caller: &'a CallerContext,
        _agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<TerminateResult, AgentCoordinationError>> {
        Box::pin(async move { Err(Stub::unimplemented()) })
    }

    fn resume_stopped<'a>(
        &'a self,
        _parent_session: &'a SessionId,
        _agent_id: &'a AgentId,
        _message: &'a str,
    ) -> BoxFuture<'a, Result<ResumeResult, AgentCoordinationError>> {
        Box::pin(async move { Err(Stub::unimplemented()) })
    }

    fn send_message<'a>(
        &'a self,
        _parent_session: &'a SessionId,
        _agent_id: &'a AgentId,
        _message: &'a str,
    ) -> BoxFuture<'a, Result<SubagentMessageResult, AgentCoordinationError>> {
        Box::pin(async move { Err(Stub::unimplemented()) })
    }

    fn query_recovery_candidates<'a>(
        &'a self,
        _parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<RecoveryCandidate>, AgentCoordinationError>> {
        Box::pin(async move { Err(Stub::unimplemented()) })
    }

    fn batch_recover<'a>(
        &'a self,
        _parent_session: &'a SessionId,
        _agent_ids: &'a [AgentId],
    ) -> BoxFuture<'a, Result<RecoveryPipelineResult, AgentCoordinationError>> {
        Box::pin(async move { Err(Stub::unimplemented()) })
    }

    fn get_subagent_result<'a>(
        &'a self,
        _parent_session: &'a SessionId,
        _agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<SubagentResult, AgentCoordinationError>> {
        Box::pin(async move { Err(Stub::unimplemented()) })
    }

    fn wait_subagents<'a>(
        &'a self,
        _parent_session: &'a SessionId,
        _agent_ids: &'a [AgentId],
        _timeout: Option<std::time::Duration>,
    ) -> BoxFuture<'a, Result<Vec<SubagentResult>, AgentCoordinationError>> {
        Box::pin(async move { Err(Stub::unimplemented()) })
    }

    fn list_subagents<'a>(
        &'a self,
        _parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<SubagentTask>, AgentCoordinationError>> {
        Box::pin(async move { Err(Stub::unimplemented()) })
    }
}

/// 用 tokio 运行时驱动端口返回的即时 Future。
fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Runtime::new()
        .expect("the test runtime must start")
        .block_on(future)
}

#[test]
fn the_port_is_object_safe() {
    let port: Arc<dyn Subagent> = Arc::new(Stub);
    let caller = CallerContext {
        session_id: SessionId::from("session-1"),
        agent_id: AgentId::from("lead"),
        agent_type: None,
    };

    let out = block_on(port.dispatch(DispatchInput::default(), caller));

    match out {
        Ok(DispatchResult::Sync(sync)) => assert_eq!(sync.content.as_deref(), Some("lead")),
        other => panic!("the stub must dispatch synchronously, got {other:?}"),
    }
}

#[test]
fn an_unimplemented_method_reports_the_internal_error() {
    let port: Arc<dyn Subagent> = Arc::new(Stub);
    let caller = CallerContext::default();
    let agent_id = AgentId::from("agent-1");

    let out = block_on(port.terminate(&caller, &agent_id));

    match out {
        Err(error) => assert_eq!(error.code(), "internal"),
        Ok(terminated) => panic!("the stub must not terminate, got {terminated:?}"),
    }
}

#[test]
fn every_query_shape_is_reachable_through_the_port() {
    let port: Arc<dyn Subagent> = Arc::new(Stub);
    let session = SessionId::from("session-1");
    let agent_id = AgentId::from("agent-1");

    let listed = block_on(port.list_subagents(&session));
    assert!(matches!(
        listed,
        Err(AgentCoordinationError::Internal { .. })
    ));

    let waited =
        block_on(port.wait_subagents(&session, &[], Some(std::time::Duration::from_millis(0))));
    assert!(matches!(
        waited,
        Err(AgentCoordinationError::Internal { .. })
    ));

    let recovered = block_on(port.query_recovery_candidates(&session));
    assert!(matches!(
        recovered,
        Err(AgentCoordinationError::Internal { .. })
    ));

    let single = block_on(port.get_subagent_result(&session, &agent_id));
    assert!(matches!(
        single,
        Err(AgentCoordinationError::Internal { .. })
    ));

    let resumed = block_on(port.resume_stopped(&session, &agent_id, "keep going"));
    assert!(matches!(
        resumed,
        Err(AgentCoordinationError::Internal { .. })
    ));

    let batch = block_on(port.batch_recover(&session, &[agent_id]));
    assert!(matches!(
        batch,
        Err(AgentCoordinationError::Internal { .. })
    ));
}
