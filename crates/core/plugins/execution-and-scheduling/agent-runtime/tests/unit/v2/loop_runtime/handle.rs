use super::*;
use agent_runtime_contracts::execution_and_scheduling::{LoopLimits, LoopOutcome, Prompt};

#[tokio::test]
async fn settled_turn_is_cleared_before_run_returns() {
    for (max_tool_calls, outcome) in [
        (None, LoopOutcome::Completed),
        (Some(0), LoopOutcome::Stopped),
    ] {
        let input = LoopInput {
            runtime_id: "runtime".into(),
            session_id: "session".into(),
            agent_instance_id: "instance".into(),
            submission_id: "submission".into(),
            run_id: "run".into(),
            prompt: Prompt::text("test"),
            agent_context: Default::default(),
            cancellation: Default::default(),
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

        assert_eq!(ctx.report.outcome, outcome);
        assert_eq!(ctx.report.turns.len(), 1);
        assert!(ctx.report.turns[0].finalize_complete);
        assert!(!ctx.report.turns[0].turn_id.is_empty());
        assert!(ctx.current_turn().turn_id.is_empty());
    }
}
