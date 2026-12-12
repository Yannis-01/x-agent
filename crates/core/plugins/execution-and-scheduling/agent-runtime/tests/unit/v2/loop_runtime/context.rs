use super::*;
use core_contracts::CancellationToken;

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
        LoopLimits::default(),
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
    ctx.settle_deadline = Some(std::time::Instant::now() - std::time::Duration::from_secs(1));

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
        LoopContext::for_test(input.clone(), LoopLimits::default()).inheritance_tree(),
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
    let ctx = LoopContext::for_test(input, LoopLimits::default());

    assert_eq!(ctx.inheritance_tree(), Some(&tree));
}

/// 结算后本轮工作数据被清空，只留下本轮的助手文字回复。
#[test]
fn closing_a_turn_keeps_only_its_assistant_message() {
    let mut ctx = context(&CancellationToken::new());
    ctx.payload.turn.model_response = "done".into();
    ctx.payload.turn.tool_calls = vec!["Bash".into()];

    ctx.close_turn();

    assert_eq!(ctx.latest_assistant_message.as_deref(), Some("done"));
    assert!(ctx.payload.turn.model_response.is_empty());
    assert!(ctx.payload.turn.tool_calls.is_empty());
}

/// 只发起工具调用、没有文字回复的轮次不会沿用更早轮次的回复。
#[test]
fn closing_a_turn_without_text_clears_the_assistant_message() {
    let mut ctx = context(&CancellationToken::new());
    ctx.latest_assistant_message = Some("earlier".into());

    ctx.close_turn();

    assert_eq!(ctx.latest_assistant_message, None);
}
