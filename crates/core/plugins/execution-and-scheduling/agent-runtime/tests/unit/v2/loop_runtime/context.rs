use super::*;
use core_contracts::CancellationToken;
use core_contracts::structured_model::ContentBlock;
use super::super::llm::LlmOutcome;

/// 创建一个使用给定取消令牌的上下文。
fn context(cancellation: &CancellationToken) -> LoopContext {
    LoopContext::for_test(
        LoopInput {
            is_mute: None,
            runtime_id: "runtime".into(),
            session_id: "session".into(),
            agent_instance_id: "instance".into(),
            submission_id: "submission".into(),
            run_id: "run".into(),
            prompt: Prompt::text("test"),
            agent_context: Default::default(),
            cancellation: cancellation.clone(),
            origin: InputOrigin::User,
            limits: LoopLimits::default(),
        },
    )
}

/// 没有被取消的运行，结算写入不受时限约束。
#[test]
fn settlement_writes_are_not_limited_until_the_run_is_cancelled() {
    let mut ctx = context(&CancellationToken::new());

    assert_eq!(ctx.settle_budget(), None);
}

/// 取消之后的结算写入共用一个时限，它从第一次写入开始计时，之后的写入不会重新计时。
#[test]
fn settlement_writes_share_one_time_limit_started_at_the_first_write() {
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    let mut ctx = context(&cancellation);

    let first = ctx
        .settle_budget()
        .expect("a cancelled run settles under a time limit");
    assert!(
        first <= SETTLEMENT_TIMEOUT
            && first > SETTLEMENT_TIMEOUT - std::time::Duration::from_secs(1),
        "the first write gets nearly the whole time limit: {first:?}"
    );
    assert!(
        ctx.settle_budget().unwrap() <= first,
        "a later write must not start a new time limit"
    );
}

/// 时限用完之后，后面的写入不再分到时间。
#[test]
fn settlement_writes_get_no_time_once_the_time_limit_has_passed() {
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    let mut ctx = context(&cancellation);
    ctx.internal.settlement.deadline =
        Some(std::time::Instant::now() - std::time::Duration::from_secs(1));

    assert_eq!(ctx.settle_budget(), Some(std::time::Duration::ZERO));
}

/// Waterfall 写入的 prompt 覆盖在采纳时替换本次 Run 的输入，并被取走以免重复生效。
#[test]
fn adopting_a_payload_replaces_the_prompt_once() {
    let mut ctx = context(&CancellationToken::new());
    let mut payload = ctx.payload.clone();
    payload.prompt = Some(Prompt::text("rewritten"));

    ctx.adopt_payload(payload);

    assert_eq!(ctx.prompt().text, "rewritten");
    assert!(
        ctx.payload.prompt.is_none(),
        "the override is consumed, so later waterfalls cannot see it"
    );
}

/// 没有 prompt 覆盖时沿用创建时绑定的输入。
#[test]
fn adopting_a_payload_without_an_override_keeps_the_original_prompt() {
    let mut ctx = context(&CancellationToken::new());
    let payload = ctx.payload.clone();

    ctx.adopt_payload(payload);

    assert_eq!(ctx.prompt().text, "test");
}

/// 继承树是 Run 输入的一部分：没有结构事实时为空，登记后原样读出。
#[test]
fn inheritance_tree_is_exposed_from_the_run_context() {
    let cancellation = CancellationToken::new();
    let input = LoopInput {
        is_mute: None,
        runtime_id: "runtime".into(),
        session_id: "session".into(),
        agent_instance_id: "instance".into(),
        submission_id: "submission".into(),
        run_id: "run".into(),
        prompt: Prompt::text("test"),
        agent_context: Default::default(),
        cancellation: cancellation.clone(),
        origin: InputOrigin::User,
        limits: LoopLimits::default(),
    };
    assert_eq!(
        LoopContext::for_test(input.clone()).inheritance_tree(),
        None
    );

    let tree = InheritanceTree {
        agent_id: "child".into(),
        children: Vec::new(),
        is_current: true,
    };
    let input = LoopInput {
        is_mute: None,
        agent_context: Arc::new(AgentContext {
            inheritance_tree: Some(tree.clone()),
            ..AgentContext::default()
        }),
        ..input
    };
    let ctx = LoopContext::for_test(input);

    assert_eq!(ctx.inheritance_tree(), Some(&tree));
}

/// 结算时小结归档，最近回复取自本轮模型结局的正文；工作区随后释放。
#[test]
fn archiving_a_turn_keeps_the_assistant_text_and_archives_the_summary() {
    let mut ctx = context(&CancellationToken::new());
    ctx.open_turn();
    ctx.turn_mut().llm.outcome = Some(LlmOutcome::completed(
        vec![ContentBlock::Text {
            text: "done".into(),
            citations: None,
            cache_control: None,
        }],
        Default::default(),
    ));
    ctx.archive_turn();
    ctx.release_turn();

    assert_eq!(ctx.internal.last_reply.as_deref(), Some("done"));
    assert_eq!(ctx.turns().len(), 1);
    assert!(ctx.turn.is_none());
}

/// 只发起工具调用、没有文字回复的轮次不会沿用更早轮次的回复。
#[test]
fn archiving_a_turn_without_text_clears_the_last_reply() {
    let mut ctx = context(&CancellationToken::new());
    ctx.internal.last_reply = Some("earlier".into());
    ctx.open_turn();
    ctx.turn_mut().llm.outcome = Some(LlmOutcome::completed(
        Vec::new(),
        Default::default(),
    ));

    ctx.archive_turn();

    assert_eq!(ctx.internal.last_reply, None);
}

/// 续推裁决归属于作出它的那一轮；下一轮开启时补上启动标记。
#[test]
fn decisions_follow_the_turn_that_made_them() {
    let mut ctx = context(&CancellationToken::new());
    ctx.open_turn();
    ctx.archive_turn();
    ctx.record_decision(Continuation {
        is_continue: true,
        source: "goal".into(),
        reason: "keep going".into(),
        input: None,
    });
    ctx.open_turn();

    let history = ctx.build_report().continuation_history;
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].turn_id, ctx.turns()[0].turn_id);
    assert!(history[0].is_continue && history[0].started_next_turn);
    assert_eq!(history[0].source, "goal");
}
/// 用量未知只在"没有明确错误"时构成停止原因：中止造成的未知用量留给续推扩展裁决。
#[test]
fn unknown_usage_only_stops_a_run_without_a_clear_error() {
    // 有明确错误：预算检查不登记停止原因（运行是否继续由续推扩展决定）。
    let mut ctx = context(&CancellationToken::new());
    ctx.open_turn();
    ctx.record_model_usage(true, None);
    ctx.record_error(
        ErrorPhase::ModelRequest,
        LoopErrorReason::HandlerFailed,
        "loop_detected".to_owned(),
    );
    ctx.check_model_budget();
    assert_eq!(ctx.stop_reason(), None, "有明确错误时不应按预算停止");

    // 没有错误：用量未知仍按预算停止处理。
    let mut ctx = context(&CancellationToken::new());
    ctx.open_turn();
    ctx.record_model_usage(true, None);
    ctx.check_model_budget();
    assert_eq!(ctx.stop_reason(), Some(StopReason::UnknownUsage));
}
