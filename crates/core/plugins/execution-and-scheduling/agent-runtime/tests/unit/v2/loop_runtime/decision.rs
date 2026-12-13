use super::*;
use model_access_contracts::inference::ContentBlock;

/// 构造一个已结算的轮次，附带已完成的工具调用和错误。
fn settled_turn(tool_calls: Vec<ContentBlock>, errors: Vec<LoopError>) -> LoopContext {
    let mut ctx = LoopContext::for_test(
        LoopInput {
            is_mute: None,
            runtime_id: "rt".into(),
            session_id: "s".into(),
            agent_instance_id: "a".into(),
            submission_id: "sub".into(),
            run_id: "r".into(),
            agent_context: Default::default(),
            prompt: Prompt::text("hello"),
            cancellation: Default::default(),
            origin: InputOrigin::User,
            limits: LoopLimits::default(),
        },
    );
    ctx.open_turn();
    ctx.turn_mut().summary.errors = errors;
    ctx.turn_mut().tools = super::super::tool_batch::ToolBatch::from_content(&tool_calls);
    ctx
}

/// 出现在模型请求阶段的瞬时错误。
fn transient_error() -> LoopError {
    LoopError {
        turn_id: None,
        phase: ErrorPhase::ModelRequest,
        reason: LoopErrorReason::Transient,
        message: String::new(),
        retryable: true,
    }
}

#[test]
fn a_final_answer_asks_and_tool_calls_continue() {
    let engine = LoopEngine::new();
    assert_eq!(
        engine.check_turn_end(&settled_turn(Vec::new(), Vec::new())),
        TurnCheck::Ask { fails: false }
    );
    assert_eq!(
        engine.check_turn_end(&settled_turn(
            vec![ContentBlock::ToolUse {
                id: "call".into(),
                name: "tool".into(),
                input: serde_json::json!({}),
                caller: None,
                cache_control: None,
            }],
            Vec::new(),
        )),
        TurnCheck::Decided(TurnDecision::NextTurn)
    );
}

#[test]
fn an_error_asks_unless_it_is_already_a_retry() {
    let engine = LoopEngine::new();
    let ctx = settled_turn(Vec::new(), vec![transient_error()]);
    assert_eq!(engine.check_turn_end(&ctx), TurnCheck::Ask { fails: true });
    // 引擎决定重试这个错误之后，重试的那一轮再次出现同一个错误时不再重试。
    let retry_turn = settled_turn(Vec::new(), vec![transient_error()]);
    retry_turn
        .stop_state()
        .lock()
        .unwrap()
        .retrying(LoopErrorReason::Transient);
    assert_eq!(
        engine.check_turn_end(&retry_turn),
        TurnCheck::Decided(TurnDecision::Stop(LoopOutcome::Failed))
    );
}

#[test]
fn interruption_and_extension_stop_win_over_an_error() {
    let engine = LoopEngine::new();
    let ctx = settled_turn(Vec::new(), vec![transient_error()]);
    ctx.stop_state().lock().unwrap().interrupt();
    assert_eq!(
        engine.check_turn_end(&ctx),
        TurnCheck::Decided(TurnDecision::Stop(LoopOutcome::Interrupted))
    );
    let ctx = settled_turn(Vec::new(), vec![transient_error()]);
    ctx.stop_state()
        .lock()
        .unwrap()
        .stop(StopReason::Requested("limit".into()));
    assert_eq!(
        engine.check_turn_end(&ctx),
        TurnCheck::Decided(TurnDecision::Stop(LoopOutcome::Stopped))
    );
}
