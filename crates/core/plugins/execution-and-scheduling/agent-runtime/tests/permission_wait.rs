//! 权限通知驱动实例等待态：`permission.asked` 置为 `requires_action`，该会话的
//! 待审批计数归零后恢复运行；每次切换同时发布 agent 事件与状态变化事件。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    self as ev, RunContinuation, RunContinuationInput, RunContinuationWaterfall,
};
use agent_runtime_contracts::services::execution_and_scheduling::*;
use codeagent_plugin_agent_runtime::{AgentHandle, AgentRuntimeController};
use cordis_plugin_sdk::{Listener, PluginRunContext};
use permission_contracts::PendingAsksError;
use permission_contracts::events::{
    EventEnvelope, PermissionReply, PermissionRequestAsked, PermissionRequestAskedProperties,
    PermissionRequestOutcome, PermissionRequestResolved, PermissionRequestResolvedProperties,
    PublicEvent,
};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

mod support;
use support::pending_asks::FakePendingAsks;

fn request(session: &str) -> RunAgentRequest {
    RunAgentRequest::new(
        session.into(),
        Prompt::text("hello"),
        AgentOptions::new("agent".into(), "assistant"),
    )
}

/// 测试用的事件标识和时间，格式与发布方生成的一致。
const TEST_EVENT_ID: &str = "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21";
const TEST_EVENT_TIME: &str = "2026-12-08T02:08:00.407Z";

fn asked(session: &str, id: &str) -> EventEnvelope<PermissionRequestAskedProperties> {
    PermissionRequestAsked::envelope(
        TEST_EVENT_ID.into(),
        TEST_EVENT_TIME.into(),
        Some(session),
        None,
        PermissionRequestAskedProperties {
            request_id: id.into(),
            tool: "shell".into(),
            input: Default::default(),
            patterns: Vec::new(),
            always: Vec::new(),
            call_id: None,
            message_id: None,
            inheritance_tree: None,
        },
    )
}

/// 一次已批准的请求结束事件。
fn replied(session: &str, id: &str) -> EventEnvelope<PermissionRequestResolvedProperties> {
    PermissionRequestResolved::envelope(
        TEST_EVENT_ID.into(),
        TEST_EVENT_TIME.into(),
        Some(session),
        None,
        PermissionRequestResolvedProperties {
            request_id: id.into(),
            outcome: PermissionRequestOutcome::Approved,
            reply: Some(PermissionReply::Once),
            revision: 1,
            inheritance_tree: None,
        },
    )
}

/// 只由测试结束的 Loop：受理后停在运行态，直到测试发送终态报告。
struct Driver {
    input: LoopInput,
    reply: oneshot::Sender<LoopReport>,
}

impl Driver {
    fn complete(self) {
        let input = &self.input;
        let report = LoopReport::completed(
            input.runtime_id.clone(),
            input.session_id.clone(),
            input.agent_instance_id.clone(),
            input.submission_id.clone(),
            input.run_id.clone(),
        );
        let _ = self.reply.send(report);
    }
}

struct Factory(mpsc::UnboundedSender<Driver>);

struct Blocking {
    input: LoopInput,
    tx: mpsc::UnboundedSender<Driver>,
}

impl LoopFactory for Factory {
    type Handle = Blocking;

    fn create(&self, input: LoopInput) -> Result<Self::Handle, LoopCreateError> {
        Ok(Blocking {
            input,
            tx: self.0.clone(),
        })
    }
}

impl LoopHandle for Blocking {
    fn run_id(&self) -> &RunId {
        &self.input.run_id
    }
    fn status(&self) -> LoopStatus {
        LoopStatus::Running
    }
    fn abort(&self) -> AbortResult {
        AbortResult::Accepted
    }
    async fn run(&self) -> LoopReport {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Driver {
                input: self.input.clone(),
                reply,
            })
            .expect("the test keeps the driver receiver");
        rx.await.expect("the test sends the report")
    }
}

fn controlled(
    ctx: PluginRunContext,
) -> (
    AgentRuntimeController<Factory>,
    mpsc::UnboundedReceiver<Driver>,
) {
    let (tx, rx) = mpsc::unbounded_channel();
    (
        AgentRuntimeController::with_delegates(ctx, RuntimeConfig::default(), Factory(tx)).unwrap(),
        rx,
    )
}

/// 已发布事件：名称 + 关键细节（agent 状态或会话状态）。
type Seen = Arc<Mutex<Vec<(&'static str, String)>>>;

macro_rules! record {
    ($ctx:expr, $sink:expr, $event:ty, $name:literal, |$payload:ident| $detail:expr) => {{
        let sink = Arc::clone(&$sink);
        $ctx.on(Listener::<$event>::sync(move |_, $payload| {
            let $payload = &$payload.properties;
            sink.lock().unwrap().push(($name, $detail));
            Ok(())
        }))
        .unwrap()
    }};
}

fn recorded(seen: &Seen) -> Vec<(&'static str, String)> {
    seen.lock().unwrap().clone()
}

/// 让出执行权，等待异步监听器完成（测试运行时内已就绪的任务）。
async fn drain_listeners() {
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
}

/// 等到实例快照满足条件；超时即失败。
async fn wait_until(handle: &AgentHandle<Blocking>, predicate: impl Fn(&AgentSnapshot) -> bool) {
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if predicate(&handle.status()) {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("instance status did not converge");
}

fn emit_asked(ctx: &PluginRunContext, session: &str, id: &str) {
    ctx.emit::<PermissionRequestAsked>(asked(session, id))
        .unwrap();
}

fn emit_replied(ctx: &PluginRunContext, session: &str, id: &str) {
    ctx.emit::<PermissionRequestResolved>(replied(session, id))
        .unwrap();
}

/// ask 置为 requires_action；计数归零前保持等待，归零后恢复 busy 并各发一条事件。
#[tokio::test]
async fn asked_waits_until_every_pending_request_is_answered() {
    let (asks, mut entered) = FakePendingAsks::counts([1, 0]);
    let test_context = support::context_test_context().await;
    let seen = Seen::default();
    let _asked = record!(
        test_context.ctx,
        seen,
        ev::AgentAskedEvent,
        "agent-runtime/agent.asked",
        |payload| format!("{:?}", payload.agent_state.status)
    );
    let _replied = record!(
        test_context.ctx,
        seen,
        ev::AgentRepliedEvent,
        "agent-runtime/agent.replied",
        |payload| format!("{:?}", payload.agent_state.status)
    );
    let _changed = record!(
        test_context.ctx,
        seen,
        ev::AgentStatusChangedEvent,
        "agent-runtime/agent.status_changed",
        |payload| format!("{:?}", payload.status)
    );
    let (runtime, mut drivers) = controlled(test_context.ctx.clone());
    // 先挂载 Runtime，再发布计数服务：审批插件可能晚于 Agent Runtime 挂载。
    support::pending_asks::publish_pending_asks(&test_context.host, asks.clone()).await;
    let receipt = runtime.run_agent(request("s")).await.unwrap();
    let handle = runtime.get(&"s".into()).unwrap();
    let driver = drivers.recv().await.unwrap();

    emit_asked(&test_context.ctx, "s", "perm-1");
    assert_eq!(
        handle.status().agent_state.agent_status,
        AgentStatus::Pending,
        "the first ask moves the instance to pending"
    );
    assert_eq!(
        handle.status().agent_state.status,
        VisibilityStatus::RequiresAction,
        "pending projects to requires_action"
    );
    assert_eq!(
        *handle.subscribe_state().borrow(),
        handle.status().agent_state,
        "the watch channel publishes the same state"
    );
    assert_eq!(
        recorded(&seen),
        vec![
            ("agent-runtime/agent.asked", "RequiresAction".to_owned()),
            (
                "agent-runtime/agent.status_changed",
                "RequiresAction".to_owned()
            ),
        ]
    );

    // 还有一条请求在等待：计数为 1，不恢复运行。
    emit_replied(&test_context.ctx, "s", "perm-1");
    assert_eq!(entered.recv().await.as_deref(), Some("s"));
    drain_listeners().await;
    assert_eq!(
        handle.status().agent_state.agent_status,
        AgentStatus::Pending
    );

    // 同一会话的第二条请求：只推进等待序号，不重复迁移。
    emit_asked(&test_context.ctx, "s", "perm-2");
    assert_eq!(
        handle.status().agent_state.status,
        VisibilityStatus::RequiresAction
    );
    emit_replied(&test_context.ctx, "s", "perm-2");
    assert_eq!(entered.recv().await.as_deref(), Some("s"));
    wait_until(&handle, |snapshot| {
        snapshot.agent_state.agent_status == AgentStatus::Running
    })
    .await;
    assert_eq!(
        handle.status().agent_state.status,
        VisibilityStatus::Busy,
        "all requests answered restores the running state"
    );
    assert_eq!(
        recorded(&seen),
        vec![
            ("agent-runtime/agent.asked", "RequiresAction".to_owned()),
            (
                "agent-runtime/agent.status_changed",
                "RequiresAction".to_owned()
            ),
            ("agent-runtime/agent.replied", "Busy".to_owned()),
            ("agent-runtime/agent.status_changed", "Busy".to_owned()),
        ],
        "each transition publishes one agent event and one state change"
    );
    assert_eq!(asks.calls(), ["s", "s"]);

    driver.complete();
    handle.wait(receipt.submission_id).await.unwrap();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 计数查询返回之前又出现新的 ask：查询结果 0 不能把状态切回运行。
#[tokio::test]
async fn new_ask_during_count_query_keeps_the_instance_waiting() {
    let (asks, mut entered, gate) = FakePendingAsks::gated_counts([0]);
    let test_context = support::context_test_context().await;
    let (runtime, mut drivers) = controlled(test_context.ctx.clone());
    support::pending_asks::publish_pending_asks(&test_context.host, asks.clone()).await;
    let receipt = runtime.run_agent(request("s")).await.unwrap();
    let handle = runtime.get(&"s".into()).unwrap();
    let driver = drivers.recv().await.unwrap();

    emit_asked(&test_context.ctx, "s", "perm-1");
    emit_replied(&test_context.ctx, "s", "perm-1");
    assert_eq!(entered.recv().await.as_deref(), Some("s"));

    // 查询尚未返回时又收到 ask：等待序号前移，本次回复结果作废。
    emit_asked(&test_context.ctx, "s", "perm-2");
    gate.notify_one();
    drain_listeners().await;
    assert_eq!(
        handle.status().agent_state.status,
        VisibilityStatus::RequiresAction,
        "a newer ask keeps the instance waiting"
    );

    driver.complete();
    handle.wait(receipt.submission_id).await.unwrap();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 计数查询失败时保持等待，下一次回复重试并恢复运行。
#[tokio::test]
async fn failed_count_query_keeps_waiting_and_retries_on_the_next_reply() {
    let (asks, mut entered) = FakePendingAsks::results([
        Err(PendingAsksError::Unavailable("store offline".into())),
        Ok(0),
    ]);
    let test_context = support::context_test_context().await;
    let (runtime, mut drivers) = controlled(test_context.ctx.clone());
    support::pending_asks::publish_pending_asks(&test_context.host, asks.clone()).await;
    let receipt = runtime.run_agent(request("s")).await.unwrap();
    let handle = runtime.get(&"s".into()).unwrap();
    let driver = drivers.recv().await.unwrap();

    emit_asked(&test_context.ctx, "s", "perm-1");
    emit_replied(&test_context.ctx, "s", "perm-1");
    assert_eq!(entered.recv().await.as_deref(), Some("s"));
    drain_listeners().await;
    assert_eq!(
        handle.status().agent_state.status,
        VisibilityStatus::RequiresAction,
        "an unavailable count cannot prove the wait is over"
    );

    emit_replied(&test_context.ctx, "s", "perm-1");
    assert_eq!(entered.recv().await.as_deref(), Some("s"));
    wait_until(&handle, |snapshot| {
        snapshot.agent_state.agent_status == AgentStatus::Running
    })
    .await;
    assert_eq!(asks.calls(), ["s", "s"]);

    driver.complete();
    handle.wait(receipt.submission_id).await.unwrap();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 没有实例的会话或已经恢复运行的实例不再查询审批存储。
#[tokio::test]
async fn replies_without_a_waiting_instance_do_not_query_the_store() {
    let (asks, mut entered) = FakePendingAsks::counts([]);
    let test_context = support::context_test_context().await;
    let (runtime, mut drivers) = controlled(test_context.ctx.clone());
    support::pending_asks::publish_pending_asks(&test_context.host, asks.clone()).await;
    let receipt = runtime.run_agent(request("s")).await.unwrap();
    let handle = runtime.get(&"s".into()).unwrap();
    let driver = drivers.recv().await.unwrap();

    emit_replied(&test_context.ctx, "missing", "perm-1");
    emit_replied(&test_context.ctx, "s", "perm-1");
    drain_listeners().await;
    assert!(asks.calls().is_empty(), "no query without a waiting ask");
    assert!(entered.try_recv().is_err());
    assert_eq!(
        handle.status().agent_state.status,
        VisibilityStatus::Busy,
        "a stray reply does not change the running state"
    );

    driver.complete();
    handle.wait(receipt.submission_id).await.unwrap();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 权限请求还没有回复时 Loop 返回：实例不询问插件是否续推（Agent 在等待用户回复，不是运行态），
/// 由原有的结算路径收尾；worker 不会 panic，实例随后照常受理并执行新的输入。
#[tokio::test]
async fn a_loop_that_returns_while_awaiting_permission_does_not_ask_about_continuing() {
    let (asks, _entered) = FakePendingAsks::counts([1]);
    let test_context = support::context_test_context().await;
    let seen = Seen::default();
    let _completed = record!(
        test_context.ctx,
        seen,
        ev::AgentCompletedEvent,
        "agent-runtime/agent.completed",
        |payload| format!("{:?}|{:?}", payload.outcome, payload.agent_state)
    );
    let inquiries = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let inquiries_in = Arc::clone(&inquiries);
    test_context
        .ctx
        .on(Listener::<RunContinuationWaterfall>::around(
            move |_, _: RunContinuationInput, _next| {
                inquiries_in.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Box::pin(async { Ok(RunContinuation::Stop) })
            },
        ))
        .unwrap();
    let (runtime, mut drivers) = controlled(test_context.ctx.clone());
    // 先挂载 Runtime，再发布计数服务：审批插件可能晚于 Agent Runtime 挂载。
    support::pending_asks::publish_pending_asks(&test_context.host, asks.clone()).await;
    let receipt = runtime.run_agent(request("s")).await.unwrap();
    let handle = runtime.get(&"s".into()).unwrap();
    let driver = drivers.recv().await.unwrap();

    // 权限请求没有得到回复：Agent 进入等待态，Loop 仍在运行。
    emit_asked(&test_context.ctx, "s", "perm-1");
    assert_eq!(
        handle.status().agent_state.agent_status,
        AgentStatus::Pending,
        "the instance is waiting for the user's reply"
    );
    assert_eq!(handle.status().agent_state.loop_status, LoopStatus::Running);

    // Loop 在等待期间返回。
    driver.complete();

    // 结算在 worker 任务里进行：等到终态可取，worker 已经处理完这次返回。
    let settled = tokio::time::timeout(Duration::from_secs(5), handle.wait(receipt.submission_id))
        .await
        .expect("the run must settle even while the agent awaits a reply")
        .unwrap();
    assert!(
        matches!(settled.outcome, SubmissionOutcome::Executed(_)),
        "{:?}",
        settled.outcome
    );
    // 实例仍然可用：worker 没有 panic，状态锁没有被污染。
    let after = handle.status();
    assert_eq!(after.agent_state.agent_status, AgentStatus::Idle);
    assert_eq!(
        after.agent_state.loop_status,
        LoopStatus::Idle,
        "返回的 Loop 由原有的结算路径结束"
    );
    assert_eq!(after.agent_state.status, VisibilityStatus::Idle);
    assert_eq!(
        inquiries.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "Agent 等待用户回复时不询问续推"
    );
    let recorded = recorded(&seen);
    assert_eq!(
        recorded.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
        ["agent-runtime/agent.completed"],
        "这次运行照常发布结束事件"
    );

    // 实例之后还能受理并执行新的输入。
    let next = runtime.run_agent(request("s")).await.unwrap();
    assert!(
        matches!(next.disposition, RunDisposition::Started { .. }),
        "{:?}",
        next.disposition
    );
    let driver = drivers.recv().await.unwrap();
    assert_eq!(driver.input.prompt.text, "hello");
    driver.complete();
    handle.wait(next.submission_id).await.unwrap();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// SDV: additional sessions must enter and finish their loops while the first
/// actor is still waiting. An admission receipt alone is insufficient.
#[tokio::test]
async fn pending_actor_does_not_block_sibling_execution() {
    let test = support::context_test_context().await;
    let (runtime, mut drivers) = controlled(test.ctx.clone());
    let first = runtime.run_agent(request("pending")).await.unwrap();
    let actor = runtime.get(&"pending".into()).unwrap();
    let first_loop = drivers.recv().await.unwrap();
    emit_asked(&test.ctx, "pending", "ask-1");
    assert_eq!(
        actor.status().agent_state.status,
        VisibilityStatus::RequiresAction
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        for i in 0..16 {
            let name = format!("sibling-{i}");
            let receipt = runtime.run_agent(request(&name)).await.unwrap();
            let sibling = runtime.get(&name.into()).unwrap();
            let driver = drivers.recv().await.unwrap();
            driver.complete();
            sibling.wait(receipt.submission_id).await.unwrap();
            assert_eq!(
                actor.status().agent_state.status,
                VisibilityStatus::RequiresAction
            );
        }
    })
    .await
    .expect("waiting actor blocked another session");
    first_loop.complete();
    actor.wait(first.submission_id).await.unwrap();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

#[path = "support/tool_services.rs"]
mod tool_services;

/// Exercise the real runtime and streaming call boundary. Only a polled provider
/// stream can acquire the one permit. Queuing a receipt cannot increment calls.
#[tokio::test]
async fn approval_wait_does_not_hold_the_only_model_permit() {
    use codeagent_plugin_agent_runtime::AgentRuntimePlugin;
    use cordis_plugin_sdk::Runtime;
    use futures_util::StreamExt;
    use model_access_contracts::inference::{Chunk, ContentBlock};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use support::loop_services::{
        TestModel, final_answer, prepared, publish_model, publish_session_backed_context,
    };
    use tool_execution_contracts::ToolAuthority;
    let host = Runtime::new(tokio::runtime::Handle::current());
    let _session = publish_session_backed_context(&host).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let slot = Arc::new(tokio::sync::Semaphore::new(1));
    let model = TestModel({
        let calls = calls.clone();
        let slot = slot.clone();
        move |_| {
            let calls = calls.clone();
            let slot = slot.clone();
            Ok(prepared(move |_| {
                futures_util::stream::once(async move {
                    let permit = slot.acquire_owned().await.unwrap();
                    let n = calls.fetch_add(1, Ordering::SeqCst);
                    let chunks = if n == 0 {
                        let call = ContentBlock::ToolUse {
                            id: "a".into(),
                            name: "fast".into(),
                            input: serde_json::json!({ "value": "a" }),
                            caller: None,
                            cache_control: None,
                        };
                        vec![
                            Chunk::BlockCompleted {
                                block_index: 0,
                                block: call.clone(),
                            },
                            support::loop_services::reply(vec![call], 1),
                        ]
                    } else {
                        vec![final_answer()]
                    };
                    futures_util::stream::iter(chunks).map(move |item| {
                        let _hold = &permit;
                        item
                    })
                })
                .flatten()
                .boxed()
            }))
        }
    });
    publish_model(&host, model).await;
    let tools = tool_services::FakeToolRuntime::new();
    tools.hold_invocation("a");
    tool_services::publish_tools(&host, &tools).await;
    let ctx = host.context();
    let _activation = ctx
        .plugin(AgentRuntimePlugin, Some(Arc::new(ToolAuthority::new())))
        .await
        .unwrap();
    let runtime = ctx.lease::<AgentRuntimeService>().unwrap();
    let trial = async {
        let first = runtime.api.run_agent(request("pending")).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while tools.invoked_ids().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("provider did not reach the tool boundary");
        ctx.emit::<PermissionRequestAsked>(asked("pending", "ask-1"))
            .unwrap();
        let waiting = || {
            runtime
                .api
                .list()
                .unwrap()
                .iter()
                .any(|a| a.agent_state.status == VisibilityStatus::RequiresAction)
        };
        assert!(waiting());
        assert_eq!(slot.available_permits(), 1);
        for n in 1..=16 {
            let sid = format!("sibling-{n}");
            let receipt = runtime.api.run_agent(request(&sid)).await.unwrap();
            let report = runtime
                .api
                .wait_submission(&sid.into(), &receipt.submission_id)
                .await
                .unwrap();
            assert!(
                matches!(&report.outcome,SubmissionOutcome::Executed(r) if r.outcome==LoopOutcome::Completed)
            );
            assert_eq!(calls.load(Ordering::SeqCst), n + 1);
            assert!(waiting());
        }
        ctx.emit::<PermissionRequestResolved>(replied("pending", "ask-1"))
            .unwrap();
        tools.resume_invocation("a");
        tools.release("a");
        runtime
            .api
            .wait_submission(&"pending".into(), &first.submission_id)
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 18);
        runtime.api.shutdown(ShutdownMode::Graceful).await.unwrap();
    };
    tokio::time::timeout(Duration::from_secs(15), trial)
        .await
        .expect("one-slot model stalled");
}
