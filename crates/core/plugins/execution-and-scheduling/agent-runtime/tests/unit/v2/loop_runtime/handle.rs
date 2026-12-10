use super::*;
use agent_runtime_contracts::execution_and_scheduling::{
    InputOrigin, LoopLimits, LoopOutcome, Prompt,
};

/// 引擎没有宿主上下文时缺少必需的会话服务：运行在写入用户输入处失败，不开启轮次，
/// 当前轮次保持为空。工具调用上限不影响这一结果。
#[tokio::test]
async fn a_run_without_a_session_service_never_opens_a_turn() {
    for max_tool_calls in [None, Some(0)] {
        let input = LoopInput {
            is_mute: None,
            runtime_id: "runtime".into(),
            session_id: "session".into(),
            agent_instance_id: "instance".into(),
            submission_id: "submission".into(),
            run_id: "run".into(),
            prompt: Prompt::text("test"),
            agent_context: Default::default(),
            cancellation: Default::default(),
            origin: InputOrigin::User,
            limits: LoopLimits::default(),
        };
        let limits = LoopLimits {
            max_tool_calls,
            ..Default::default()
        };
        let handle =
            DefaultLoopHandle::new(input.clone(), LoopEngine::new().with_limits(limits.clone()));
        let mut ctx = LoopContext::for_test(input, limits);
        handle.control.lock().unwrap().status = LoopStatus::Running;

        handle.execute(&mut ctx).await;

        assert_eq!(ctx.report.outcome, LoopOutcome::Failed);
        assert_eq!(ctx.report.turns.len(), 0);
        assert_eq!(ctx.report.errors[0].phase, ErrorPhase::LoopStart);
        assert_eq!(ctx.report.errors[0].reason, LoopErrorReason::HandlerFailed);
        assert!(ctx.current_turn().turn_id.is_empty());
    }
}
