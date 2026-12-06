use super::*;
use agent_runtime_contracts::execution_and_scheduling::{
    AgentContext, AgentId, LoopInput, LoopLimits, Prompt,
};
use core_contracts::{
    AgentId as RuntimeAgentId, CallContext, RequestId, SessionId, SubjectId, ToolCallId, TraceId,
};
use std::sync::{Arc, Mutex};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolCall, ToolCallContext, ToolExecutionMode, ToolInfo,
    ToolName, ToolRegistrationOwner,
};

use super::super::tool_batch::CallEffect;

/// 三个槽位，依次放入“第一个、第二个、第三个”的结果。
fn filled_slots() -> ResultSlots<ToolResult> {
    let mut slots = ResultSlots::new(3);
    slots.put(0, ToolResult::Completed("first".into()));
    slots.put(1, ToolResult::Cancelled);
    slots.put(2, ToolResult::Failed("third".into()));
    slots
}

#[test]
fn ut_every_slot_filled_returns_results_in_call_order() {
    let results = collected(filled_slots());
    assert_eq!(
        results,
        [
            ToolResult::Completed("first".into()),
            ToolResult::Cancelled,
            ToolResult::Failed("third".into())
        ]
    );
}

#[test]
#[should_panic(expected = "every tool call writes a result")]
fn ut_a_slot_without_a_result_is_never_replaced_by_an_empty_list() {
    // 中间一个调用没有结果：取出时必须暴露出来，不能悄悄变成“本轮没有结果”。
    let mut slots = ResultSlots::new(3);
    slots.put(0, ToolResult::Completed("first".into()));
    slots.put(2, ToolResult::Failed("third".into()));
    let _ = collected(slots);
}

/// 单元测试用的工具运行时：记录它收到的准备和执行，并按测试的指定回答。
///
/// 它不连接任何服务。测试用它来构造真实服务无法构造的情形，例如准备到一半时服务调用
/// 本身出错。
struct ScriptedRuntime {
    /// 收到准备请求的调用标识，按收到的顺序。
    prepared: Mutex<Vec<String>>,
    /// 收到执行请求的调用标识，按收到的顺序。
    invoked: Mutex<Vec<String>>,
    /// 准备这个调用时服务调用本身出错；它之后的调用不会再被准备。
    fails_at: String,
    /// 必须独占执行的调用；没有列出的调用都可以与其他调用同时执行。
    exclusive: Vec<String>,
}

impl ScriptedRuntime {
    /// 创建一个替身：准备 `fails_at` 这个调用时服务调用本身出错，其余调用准备成功。
    ///
    /// 所有调用都可以与其他调用同时执行；需要独占调用的测试用 [`Self::with_exclusive`]。
    fn new(fails_at: &str) -> Self {
        Self {
            prepared: Mutex::new(Vec::new()),
            invoked: Mutex::new(Vec::new()),
            fails_at: fails_at.to_owned(),
            exclusive: Vec::new(),
        }
    }

    /// 让 `ids` 里的调用必须独占执行；返回修改后的替身，便于链式调用。
    fn with_exclusive(mut self, ids: &[&str]) -> Self {
        self.exclusive = ids.iter().map(|id| (*id).to_owned()).collect();
        self
    }

    /// 返回收到准备请求的调用标识，按收到的顺序。
    fn prepared(&self) -> Vec<String> {
        self.prepared.lock().unwrap().clone()
    }

    /// 返回收到执行请求的调用标识，按收到的顺序。
    fn invoked(&self) -> Vec<String> {
        self.invoked.lock().unwrap().clone()
    }
}

impl BatchRuntime for ScriptedRuntime {
    fn prepare<'a>(
        &'a self,
        _: &'a LoopContext,
        call: &'a ToolCallRef<'a>,
    ) -> Pin<Box<dyn Future<Output = Option<PreparedSlot<ToolPreparedCall>>> + Send + 'a>> {
        Box::pin(async move {
            self.prepared.lock().unwrap().push(call.id.to_owned());
            if call.id == self.fails_at {
                return None;
            }
            let effect = if self.exclusive.iter().any(|id| id == call.id) {
                CallEffect::Exclusive
            } else {
                CallEffect::Parallel
            };
            Some(PreparedSlot::Runnable {
                effect,
                call: prepared_call(call.id),
            })
        })
    }

    fn invoke<'a>(
        &'a self,
        call: ToolPreparedCall,
    ) -> Pin<Box<dyn Future<Output = ToolResult> + Send + 'a>> {
        Box::pin(async move {
            let id = call.data().call().call_id.to_string();
            self.invoked.lock().unwrap().push(id.clone());
            ToolResult::Completed(format!("done:{id}"))
        })
    }
}

/// 构造一个待执行的调用，调用标识为 `id`；编排只按标识区分调用。
fn prepared_call(id: &str) -> ToolPreparedCall {
    let authority = ToolAuthority::new();
    let caller = authority
        .caller(
            RuntimeAgentId::new("agent".to_owned()),
            SessionId::from("session".to_owned()),
            Vec::new(),
        )
        .unwrap();
    let policy = ToolAccessPolicy::new(
        caller,
        authority.root_scope(),
        None::<std::collections::BTreeSet<ToolName>>,
        std::collections::BTreeSet::new(),
    )
    .unwrap();
    let mut request = CallContext::new(
        RequestId::new("request"),
        TraceId::new("trace"),
        std::time::Instant::now() + std::time::Duration::from_secs(60),
        SubjectId::from("test"),
    );
    // 请求上下文里的会话必须与调用方的会话一致。
    request.session_id = Some(SessionId::from("session"));
    let context = ToolCallContext::new(request, policy).unwrap();
    let info = ToolInfo {
        scope: authority.root_scope(),
        schema: tool_execution_contracts::ToolSchema {
            name: ToolName::new("fast").unwrap(),
            description: "test tool".into(),
            input_schema: serde_json::json!({ "type": "object" }),
        },
        aliases: Vec::new(),
        source: tool_execution_contracts::ToolSourceId::new("test").unwrap(),
        owner: ToolRegistrationOwner::new(),
        generation: 0,
        display_order: 0,
        required_capabilities: Vec::new(),
        effect: tool_execution_contracts::ToolEffect::ReadOnly,
        subject_path: None,
    };
    let call = ToolCall {
        call_id: ToolCallId::new(id),
        name: ToolName::new("fast").unwrap(),
        arguments: serde_json::json!({}),
    };
    let data = Arc::new(tool_execution_contracts::ToolPreparedData::new(
        Arc::new(call),
        Arc::new(serde_json::json!({})),
        context,
        Arc::new(info),
        ToolExecutionMode::Parallel,
    ));
    ToolPreparedCall::new(data, ())
}

/// 为一次有三个可并行调用 `a`、`b`、`c` 的轮次创建上下文。
fn context_with_three_calls() -> LoopContext {
    let input = LoopInput {
        runtime_id: "runtime".into(),
        session_id: "session".into(),
        agent_instance_id: "instance".into(),
        submission_id: "submission".into(),
        run_id: "run".into(),
        prompt: Prompt::text("run the tools"),
        agent_context: Arc::new(AgentContext {
            agent_id: AgentId::from("agent"),
            ..Default::default()
        }),
        cancellation: Default::default(),
    };
    let mut ctx = LoopContext::for_test(input, LoopLimits::default());
    ctx.current_turn.tool_calls = ["a", "b", "c"]
        .map(|id| ContentBlock::ToolUse {
            id: id.into(),
            name: "fast".into(),
            input: serde_json::json!({}),
            caller: None,
            cache_control: None,
        })
        .to_vec();
    ctx
}

/// 用给定的工具运行时编排一轮，返回按调用顺序取出的结果。
async fn run_batch(runtime: &ScriptedRuntime, ctx: &LoopContext) -> Vec<ToolResult> {
    BatchRunner { ctx, runtime }.run_batch().await
}

/// UT for `BatchRunner::run_batch`
///
/// # Brief
/// 1. 三个调用，前两个已经准备好、待执行；准备第三个时服务调用出错。
/// 2. 确认前两个调用仍然被执行（按顺序），第三个记为不可用，取出结果时不终止运行。
#[tokio::test]
async fn ut_a_failed_service_call_keeps_the_calls_prepared_before_it() {
    let runtime = ScriptedRuntime::new("c");
    let ctx = context_with_three_calls();

    let results = run_batch(&runtime, &ctx).await;

    assert_eq!(runtime.invoked(), ["a", "b"]);
    let unavailable = ToolResult::Failed("tool runtime is unavailable".into());
    assert_eq!(
        results,
        [
            ToolResult::Completed("done:a".into()),
            ToolResult::Completed("done:b".into()),
            unavailable
        ]
    );
}

/// UT for `BatchRunner::run_batch`
///
/// # Brief
/// 1. 三个调用，第一个已经准备好；准备第二个时服务调用出错。
/// 2. 确认第二个、第三个调用没有被准备，都记为不可用，取出结果时不终止运行。
#[tokio::test]
async fn ut_a_failed_service_call_answers_the_remaining_calls_as_unavailable() {
    let runtime = ScriptedRuntime::new("b");
    let ctx = context_with_three_calls();

    let results = run_batch(&runtime, &ctx).await;

    assert_eq!(runtime.prepared(), ["a", "b"]);
    assert_eq!(runtime.invoked(), ["a"]);
    let unavailable = ToolResult::Failed("tool runtime is unavailable".into());
    assert_eq!(
        results,
        [
            ToolResult::Completed("done:a".into()),
            unavailable.clone(),
            unavailable
        ]
    );
}

/// UT for `BatchRunner::run_batch`
///
/// # Brief
/// 1. 三个调用，第一个必须独占执行，所以整批逐个执行；准备第三个调用时服务调用出错。
/// 2. 确认第一个和第二个调用已经依次执行完，结果保留；第三个记为不可用，取出结果时
///    不终止运行。
#[tokio::test]
async fn ut_a_failed_service_call_in_a_sequential_batch_keeps_earlier_results() {
    let runtime = ScriptedRuntime::new("c").with_exclusive(&["a"]);
    let ctx = context_with_three_calls();

    let results = run_batch(&runtime, &ctx).await;

    // 逐个执行：轮到第三个调用时才准备它，这时前两个调用都已经执行完。
    assert_eq!(runtime.prepared(), ["a", "b", "c"]);
    assert_eq!(runtime.invoked(), ["a", "b"]);
    let unavailable = ToolResult::Failed("tool runtime is unavailable".into());
    assert_eq!(
        results,
        [
            ToolResult::Completed("done:a".into()),
            ToolResult::Completed("done:b".into()),
            unavailable
        ]
    );
}
