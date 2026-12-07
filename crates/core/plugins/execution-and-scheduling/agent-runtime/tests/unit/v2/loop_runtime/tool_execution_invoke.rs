use super::*;
use agent_runtime_contracts::execution_and_scheduling::{
    AgentContext, AgentId, LoopInput, LoopLimits, Prompt, StopReason,
};
use core_contracts::{
    AgentId as RuntimeAgentId, CallContext, CancellationToken, RequestId, SessionId, SubjectId,
    ToolCallId, TraceId,
};
use std::collections::BTreeMap;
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
    /// 每个调用结束时的下标，按结束的先后。
    settle_log: Mutex<Vec<usize>>,
    /// 准备这个调用时服务调用本身出错；它之后的调用不会再被准备。
    fails_at: String,
    /// 必须独占执行的调用；没有列出的调用都可以与其他调用同时执行。
    exclusive: Vec<String>,
    /// 执行后一直不返回的调用，直到测试用 [`Self::release`] 放行。
    hanging: Vec<String>,
    /// 挂起的调用等待的放行信号，按调用标识索引。
    released: Mutex<BTreeMap<String, Arc<tokio::sync::Notify>>>,
    /// 执行在返回之前被释放的调用，按释放的先后。
    dropped: Mutex<Vec<String>>,
    /// 执行一开始就取消本次运行的调用；用来把取消安放在一次执行的结果就绪之前。
    cancels: Vec<String>,
    /// 执行 `cancels` 里的调用时要取消的令牌；没有设置时不取消任何运行。
    cancellation: Option<CancellationToken>,
}

impl ScriptedRuntime {
    /// 创建一个替身：准备 `fails_at` 这个调用时服务调用本身出错，其余调用准备成功。
    ///
    /// 所有调用都可以与其他调用同时执行；需要独占调用的测试用 [`Self::with_exclusive`]。
    fn new(fails_at: &str) -> Self {
        Self {
            prepared: Mutex::new(Vec::new()),
            invoked: Mutex::new(Vec::new()),
            settle_log: Mutex::new(Vec::new()),
            fails_at: fails_at.to_owned(),
            exclusive: Vec::new(),
            hanging: Vec::new(),
            released: Mutex::new(BTreeMap::new()),
            dropped: Mutex::new(Vec::new()),
            cancels: Vec::new(),
            cancellation: None,
        }
    }

    /// 让 `ids` 里的调用必须独占执行；返回修改后的替身，便于链式调用。
    fn with_exclusive(mut self, ids: &[&str]) -> Self {
        self.exclusive = ids.iter().map(|id| (*id).to_owned()).collect();
        self
    }

    /// 让 `ids` 里的调用执行后一直不返回，直到测试用 [`Self::release`] 放行。
    fn with_hanging(mut self, ids: &[&str]) -> Self {
        self.hanging = ids.iter().map(|id| (*id).to_owned()).collect();
        self
    }

    /// 放行一个挂起的调用，让它返回成功；调用还没有挂起时，放行在它挂起之后生效。
    fn release(&self, id: &str) {
        self.release_signal(id).notify_one();
    }

    /// 取一个调用的放行信号；该调用还没有信号时新建一个。
    fn release_signal(&self, id: &str) -> Arc<tokio::sync::Notify> {
        Arc::clone(
            self.released
                .lock()
                .unwrap()
                .entry(id.to_owned())
                .or_default(),
        )
    }

    /// 让 `ids` 里的调用在开始执行时取消 `ctx` 的本次运行。
    fn cancelling(mut self, ctx: &LoopContext, ids: &[&str]) -> Self {
        self.cancels = ids.iter().map(|id| (*id).to_owned()).collect();
        self.cancellation = Some(ctx.input.cancellation.clone());
        self
    }

    /// 返回在返回之前被释放的调用标识，按释放的先后。
    fn dropped(&self) -> Vec<String> {
        self.dropped.lock().unwrap().clone()
    }

    /// 返回收到准备请求的调用标识，按收到的顺序。
    fn prepared(&self) -> Vec<String> {
        self.prepared.lock().unwrap().clone()
    }

    /// 返回收到执行请求的调用标识，按收到的顺序。
    fn invoked(&self) -> Vec<String> {
        self.invoked.lock().unwrap().clone()
    }

    /// 返回每个调用结束时的下标，按结束的先后。
    fn settle_log(&self) -> Vec<usize> {
        self.settle_log.lock().unwrap().clone()
    }
}

/// 一次执行被释放时把调用记为“已丢弃”。正常返回前把 `armed` 置为假，所以只有
/// 在返回之前被释放的执行才会留下记录。
struct DropFlag<'a> {
    /// 被丢弃的调用标识。
    id: String,
    /// 记录丢弃的列表。
    dropped: &'a Mutex<Vec<String>>,
    /// 为真时释放会留下记录。
    armed: bool,
}

impl Drop for DropFlag<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.dropped.lock().unwrap().push(self.id.clone());
        }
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
    ) -> Pin<Box<dyn Future<Output = (ToolResult, Option<serde_json::Value>)> + Send + 'a>> {
        Box::pin(async move {
            let id = call.data().call().call_id.to_string();
            self.invoked.lock().unwrap().push(id.clone());
            // 正常返回前解除；只有在返回之前被释放的执行才会留下记录。
            let mut guard = DropFlag {
                id: id.clone(),
                dropped: &self.dropped,
                armed: true,
            };
            let token = self
                .cancels
                .iter()
                .any(|cancels| cancels == &id)
                .then(|| self.cancellation.clone())
                .flatten();
            if let Some(token) = token {
                token.cancel();
            }
            if self.hanging.iter().any(|hanging| hanging == &id) {
                let released = self.release_signal(&id);
                released.notified().await;
            }
            guard.armed = false;
            (ToolResult::Completed(format!("done:{id}")), None)
        })
    }

    /// 记录每个调用结束时的下标；编排里结束事件紧跟这次调用发出。
    fn settle(&self, _: &LoopContext, index: usize, _: &ToolResult, _: Option<&serde_json::Value>) {
        self.settle_log.lock().unwrap().push(index);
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
    context_with_calls(&["a", "b", "c"])
}

/// 为一次有给定调用标识的可并行调用的轮次创建上下文。
fn context_with_calls(ids: &[&str]) -> LoopContext {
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
    ctx.current_turn.tool_calls = ids
        .iter()
        .map(|id| ContentBlock::ToolUse {
            id: (*id).into(),
            name: "fast".into(),
            input: serde_json::json!({}),
            caller: None,
            cache_control: None,
        })
        .collect();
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

/// 等待编排结束的上限；超过它说明循环卡在某个调用上，让测试明确失败而不是挂住。
const WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// 等到替身收到第一次执行后取消本次运行。
async fn cancel_after_first_invoke(runtime: &ScriptedRuntime, ctx: &LoopContext) {
    while runtime.invoked().is_empty() {
        tokio::task::yield_now().await;
    }
    ctx.input.cancellation.cancel();
}

/// 等到替身收到 `id` 的执行后放行它。
async fn release_after_invoke(runtime: &ScriptedRuntime, id: &str) {
    while !runtime.invoked().iter().any(|invoked| invoked == id) {
        tokio::task::yield_now().await;
    }
    runtime.release(id);
}

/// 在 [`WAIT`] 之内运行一批调用；循环没有结束时让测试失败，而不是一直挂住。
async fn run_batch_within_wait(runtime: &ScriptedRuntime, ctx: &LoopContext) -> Vec<ToolResult> {
    tokio::time::timeout(WAIT, run_batch(runtime, ctx))
        .await
        .expect("the loop did not finish the batch")
}

/// UT for `BatchRunner::run_batch`
///
/// # Brief
/// 1. 三个可并行调用，第一个的执行一直不返回；它开始执行时取消本次运行，取消落在
///    后两个调用开始之前。
/// 2. 确认循环不再等待第一个调用：它的执行被丢弃，三个调用都记为已取消，后两个没有被调用。
#[tokio::test]
async fn ut_cancellation_stops_waiting_for_a_running_parallel_call() {
    let ctx = context_with_three_calls();
    let runtime = ScriptedRuntime::new("")
        .with_hanging(&["a"])
        .cancelling(&ctx, &["a"]);

    let results = run_batch_within_wait(&runtime, &ctx).await;

    assert_eq!(
        runtime.invoked(),
        ["a"],
        "no call is invoked after the cancel"
    );
    assert_eq!(runtime.dropped(), ["a"], "the running call is dropped");
    assert_eq!(results, vec![ToolResult::Cancelled; 3]);
}

/// UT for `BatchRunner::run_batch`
///
/// # Brief
/// 1. 三个必须独占的调用，第一个的执行一直不返回；它开始执行后取消本次运行。
/// 2. 确认循环不再等待第一个调用，后两个调用没有被准备，三个调用都记为已取消。
#[tokio::test]
async fn ut_cancellation_stops_waiting_for_a_running_sequential_call() {
    let runtime = ScriptedRuntime::new("")
        .with_exclusive(&["a"])
        .with_hanging(&["a"]);
    let ctx = context_with_three_calls();

    let (results, ()) = tokio::join!(
        run_batch_within_wait(&runtime, &ctx),
        cancel_after_first_invoke(&runtime, &ctx)
    );

    assert_eq!(runtime.prepared(), ["a"]);
    assert_eq!(runtime.invoked(), ["a"]);
    assert_eq!(runtime.dropped(), ["a"]);
    assert_eq!(results, vec![ToolResult::Cancelled; 3]);
}

/// UT for `BatchRunner::run_batch`
///
/// # Brief
/// 1. 三个可并行调用；第一个调用开始执行时取消本次运行并立即返回成功，所以它的结果和
///    取消同时就绪。
/// 2. 确认第一个调用保留工具的真实结果，后两个调用记为已取消，没有任何执行被丢弃。
#[tokio::test]
async fn ut_a_result_ready_together_with_the_cancel_keeps_the_real_result() {
    let ctx = context_with_three_calls();
    let runtime = ScriptedRuntime::new("").cancelling(&ctx, &["a"]);

    let results = run_batch(&runtime, &ctx).await;

    assert_eq!(runtime.invoked(), ["a"]);
    assert_eq!(runtime.dropped(), Vec::<String>::new());
    assert_eq!(
        results,
        [
            ToolResult::Completed("done:a".into()),
            ToolResult::Cancelled,
            ToolResult::Cancelled
        ]
    );
}

/// UT for `BatchRunner::run_batch`
///
/// # Brief
/// 1. 三个可并行调用，第一个执行后一直不返回；执行之前扩展要求停止本次运行（没有触发
///    取消令牌）。第一个调用开始执行后测试才放行它。
/// 2. 确认停止不会让循环放弃工具：循环等到第一个调用被放行并返回，三个调用都保留真实
///    结果，没有任何执行被丢弃。
#[tokio::test]
async fn ut_an_extension_stop_does_not_abandon_the_running_calls() {
    let runtime = ScriptedRuntime::new("").with_hanging(&["a"]);
    let mut ctx = context_with_three_calls();
    ctx.stop(StopReason::Requested("extension".into()));

    let (results, ()) = tokio::join!(
        run_batch_within_wait(&runtime, &ctx),
        release_after_invoke(&runtime, "a")
    );

    assert_eq!(runtime.invoked(), ["a", "b", "c"]);
    assert_eq!(runtime.dropped(), Vec::<String>::new());
    assert_eq!(
        results,
        [
            ToolResult::Completed("done:a".into()),
            ToolResult::Completed("done:b".into()),
            ToolResult::Completed("done:c".into())
        ]
    );
}

/// UT for `BatchRunner::run_parallel`
///
/// # Brief
/// 1. 两个可并行调用；第一个调用执行后一直不返回，第二个调用立即返回。
/// 2. 确认第二个调用的结束事件在第一个调用返回之前就已发出，没有等同批的其他调用；第一个
///    调用被放行后结束事件随后发出，结果仍按调用顺序归集。
#[tokio::test]
async fn ut_parallel_call_completes_without_waiting_for_sibling() {
    let runtime = ScriptedRuntime::new("").with_hanging(&["a"]);
    let ctx = context_with_calls(&["a", "b"]);

    let (results, before_release) = tokio::join!(
        run_batch_within_wait(&runtime, &ctx),
        release_after_settled(&runtime, "a", 1)
    );

    assert_eq!(
        before_release,
        [1],
        "the second call settles while the first one is still running"
    );
    assert_eq!(runtime.settle_log(), [1, 0]);
    assert_eq!(
        results,
        [
            ToolResult::Completed("done:a".into()),
            ToolResult::Completed("done:b".into())
        ]
    );
}

/// 等到替身记录了 `count` 次调用结束，返回那一刻按先后排列的结束时序，然后放行 `id`。
///
/// 超过 [`WAIT`] 仍没有等到时让测试失败，而不是一直挂住。
async fn release_after_settled(runtime: &ScriptedRuntime, id: &str, count: usize) -> Vec<usize> {
    tokio::time::timeout(WAIT, async {
        while runtime.settle_log().len() < count {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the sibling call did not settle while the first call was running");
    let settled = runtime.settle_log();
    runtime.release(id);
    settled
}
