//! Legacy Loop extension compatibility: real AgentContext, phase ordering,
//! prompt override before dispatch, continuation and stop without tool execution.

#[path = "support/mod.rs"]
mod support;

use std::sync::{Arc, Mutex};

use agent_runtime_contracts::agent_kernel::{
    AgentKernelRuntimeService, AgentRuntime, LoopFactory, RunState, RunTerminal, StartRunRequest,
};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentContext, Continuation, LoopOutcome, LoopPayload, Phase, PhaseResult, StopReason,
    ToolResult,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopContinuationInput, LoopLifecycleHook, LoopLifecycleStage, LoopPhaseHook, LoopStage,
};
use codeagent_plugin_agent_kernel::r#loop::{
    LoopHookDecision, LoopHooks, LoopHostContext, NoopLoopHooks,
};
use codeagent_plugin_agent_kernel::{AgentKernel, KernelPorts, MemoryRunStore};
use core_contracts::agent_kernel::{OperationId, RunId};
use core_contracts::{SessionId, TurnId};
use futures_util::future::BoxFuture;
use support::binding;
use support::mocks::{MockModelPort, MockPolicyService, MockToolPort, ModelStep, PolicyScript};

// ---- 恢复不重放启动副作用（裁决：同一逻辑 Run 的恢复不应重新执行 BeforeLoopStart）----

/// 只记录生命周期阶段的钩子：不续推、不改写、不停止。
#[derive(Default)]
struct LifecycleCounter {
    stages: Mutex<Vec<LoopLifecycleStage>>,
}

impl LoopHooks for LifecycleCounter {
    fn lifecycle<'a>(
        &'a self,
        hook: LoopLifecycleHook,
    ) -> BoxFuture<'a, Result<LoopHookDecision, String>> {
        Box::pin(async move {
            self.stages.lock().unwrap().push(hook.stage);
            Ok(LoopHookDecision {
                payload: hook.payload,
                stop: None,
            })
        })
    }
    fn phase<'a>(&'a self, hook: LoopPhaseHook) -> BoxFuture<'a, Result<LoopHookDecision, String>> {
        Box::pin(async move {
            Ok(LoopHookDecision {
                payload: hook.payload,
                stop: None,
            })
        })
    }
    fn continuation<'a>(
        &'a self,
        _input: LoopContinuationInput,
    ) -> BoxFuture<'a, Result<Continuation, String>> {
        Box::pin(async { Ok(Continuation::default()) })
    }
    fn stage<'a>(
        &'a self,
        _stage: LoopStage,
        _context: LoopHostContext,
        _turn_id: Option<TurnId>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

fn count(hooks: &LifecycleCounter, stage: LoopLifecycleStage) -> usize {
    hooks
        .stages
        .lock()
        .unwrap()
        .iter()
        .filter(|seen| **seen == stage)
        .count()
}

/// 同一逻辑 Run 多次暂停并恢复：启动钩子 BeforeLoopStart 只执行一次。
///
/// 驱动曾只用内存标志 `lifecycle_started` 防止重复，Driver 重建后该标志归零，
/// 恢复时会把 BeforeLoopStart 重新执行一遍（实测 2 次）。现以耐久事实为准：
/// Run 中已有 `RunResumed` 即表示它被恢复过，不再执行启动钩子。
// covers: AK-F-013
#[tokio::test]
async fn resume_does_not_replay_before_loop_start() {
    use agent_runtime_contracts::agent_kernel::ResumeRunRequest;
    use support::mocks::{intent, tool_def};

    for attempt in 0..3 {
        let store = Arc::new(MemoryRunStore::new());
        let model = Arc::new(MockModelPort::new(vec![
            ModelStep::text("working").with_tools(vec![intent(
                "call-a",
                "tool-a",
                serde_json::json!({"x": 1}),
            )]),
            ModelStep::text("done"),
        ]));
        let tools = Arc::new(MockToolPort::new(
            vec![tool_def(
                "tool-a",
                agent_runtime_contracts::agent_kernel::ToolExecutionMode::Exclusive,
            )],
            binding().tool_catalog_digest,
        ));
        let policy = Arc::new(MockPolicyService::new(
            store.clone(),
            PolicyScript::NeedApproval,
        ));
        let hooks = Arc::new(LifecycleCounter::default());
        // 旧 Loop 生命周期钩子仅在存在宿主上下文时投递；按 Turn 登记，启动前即可用。
        let contexts = Arc::new(codeagent_plugin_agent_kernel::HostContextRegistry::default());
        use codeagent_plugin_agent_kernel::r#loop::LoopHostContexts as _;
        contexts.register(
            host_context(RunId::new("run-hooks")),
            TurnId::new("turn-hooks"),
        );
        let kernel = AgentKernel::new(KernelPorts {
            model,
            tools,
            store: store.clone(),
            policy,
            assembler: None,
            events: None,
            spawner: None,
            hooks: Some(hooks.clone()),
            host_context: None,
            host_contexts: Some(contexts.clone()),
        });

        let handle = kernel.start(start_request("work")).await.unwrap();

        // 等到 Run 进入等待人工审批。
        let mut revision = 0;
        for _ in 0..1000 {
            let snapshot = kernel.snapshot(handle.run_id.clone()).await.unwrap();
            if snapshot.state == RunState::WaitingExternal {
                revision = snapshot.revision;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_ne!(
            revision, 0,
            "run must reach WaitingExternal on attempt {attempt}"
        );
        assert_eq!(count(&hooks, LoopLifecycleStage::BeforeLoopStart), 1);

        // 恢复：重建驱动继续同一逻辑 Run。
        kernel
            .resume(ResumeRunRequest {
                schema_version: 1,
                operation_id: OperationId::new("op-resume"),
                run_id: handle.run_id.clone(),
                expected_revision: revision,
            })
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        let snapshot = kernel.snapshot(handle.run_id.clone()).await.unwrap();
        eprintln!(
            "[attempt {attempt}] after resume: state={:?} before_loop_start={}",
            snapshot.state,
            count(&hooks, LoopLifecycleStage::BeforeLoopStart)
        );

        // 断言放在恢复之后：恢复重建了驱动，启动钩子不得再次执行。
        assert_eq!(
            count(&hooks, LoopLifecycleStage::BeforeLoopStart),
            1,
            "resuming the same logical Run must not replay BeforeLoopStart (attempt {attempt})"
        );
    }
}

/// 崩溃后的恢复：丢弃整个内核（相当于进程退出），基于同一持久库重建内核，
/// 经恢复扫描找到 Run 并恢复。启动钩子只执行一次。
///
/// 恢复扫描本身只返回可恢复 Run 的清单，不执行任何动作；让 Run 继续的是随后的恢复调用。
/// 本用例确认这条路径同样不会重放启动副作用，且判定依据确实落在持久库里，
/// 而不是留在第一个内核的内存中。
// covers: AK-F-013
#[tokio::test]
async fn crash_recovery_scan_then_resume_does_not_replay_before_loop_start() {
    use agent_runtime_contracts::agent_kernel::{
        RecoveryScanRequest, ResumeRunRequest, ToolExecutionMode,
    };
    use codeagent_plugin_agent_kernel::r#loop::LoopHostContexts as _;
    use support::mocks::{intent, tool_def};
    use support::{sqlite_store_at, temp_db};

    let db = temp_db();
    let hooks = Arc::new(LifecycleCounter::default());
    let contexts = Arc::new(codeagent_plugin_agent_kernel::HostContextRegistry::default());
    contexts.register(
        host_context(RunId::new("run-crash")),
        TurnId::new("turn-hooks"),
    );

    // 两个内核共用同一份装配，只换存储实例，模拟崩溃前后的两个进程。
    let build = |store: Arc<codeagent_plugin_agent_kernel::SqliteRunStore>| {
        AgentKernel::new(KernelPorts {
            model: Arc::new(MockModelPort::new(vec![
                ModelStep::text("working").with_tools(vec![intent(
                    "call-a",
                    "tool-a",
                    serde_json::json!({"x": 1}),
                )]),
                ModelStep::text("done"),
            ])),
            tools: Arc::new(MockToolPort::new(
                vec![tool_def("tool-a", ToolExecutionMode::Exclusive)],
                binding().tool_catalog_digest,
            )),
            policy: Arc::new(MockPolicyService::new(
                store.clone(),
                PolicyScript::NeedApproval,
            )),
            store,
            assembler: None,
            events: None,
            spawner: None,
            hooks: Some(hooks.clone()),
            host_context: None,
            host_contexts: Some(contexts.clone()),
        })
    };

    // 崩溃前：启动 Run，走到等待人工审批后把整个内核丢弃。
    let first_store = Arc::new(sqlite_store_at(db.path()));
    let kernel = build(first_store.clone());
    let handle = kernel.start(start_request("crash")).await.unwrap();
    let mut revision = 0;
    for _ in 0..1000 {
        let snapshot = kernel.snapshot(handle.run_id.clone()).await.unwrap();
        if snapshot.state == RunState::WaitingExternal {
            revision = snapshot.revision;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_ne!(
        revision, 0,
        "run must reach WaitingExternal before the crash"
    );
    assert_eq!(count(&hooks, LoopLifecycleStage::BeforeLoopStart), 1);
    drop(kernel);
    drop(first_store);

    // 崩溃后：同一持久库、全新的进程内状态。经恢复扫描找到 Run，再恢复它。
    let second_store = Arc::new(sqlite_store_at(db.path()));
    let kernel = build(second_store);
    let batch = kernel
        .recover(RecoveryScanRequest {
            after: None,
            limit: 10,
        })
        .await
        .unwrap();
    assert!(
        !batch.runs.is_empty(),
        "recovery scan must find the interrupted run"
    );
    for entry in &batch.runs {
        let snapshot = kernel.snapshot(entry.run_id.clone()).await.unwrap();
        kernel
            .resume(ResumeRunRequest {
                schema_version: 1,
                operation_id: OperationId::new(format!("op-recover-{}", entry.run_id.as_str())),
                run_id: entry.run_id.clone(),
                expected_revision: snapshot.revision,
            })
            .await
            .unwrap();
    }
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    assert_eq!(
        count(&hooks, LoopLifecycleStage::BeforeLoopStart),
        1,
        "recovering an interrupted Run from durable storage must not replay BeforeLoopStart"
    );
}

// ---- 等待人工审批前后，阶段钩子不得重复触发 ----

/// 只记录阶段钩子调用（阶段＋结果），不续推、不改写、不停止。
#[derive(Default)]
struct PhaseCounter {
    calls: Mutex<Vec<(Phase, Option<PhaseResult>)>>,
}

impl PhaseCounter {
    fn count(&self, phase: Phase, result: PhaseResult) -> usize {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(seen_phase, seen_result)| {
                *seen_phase == phase && *seen_result == Some(result)
            })
            .count()
    }
}

impl LoopHooks for PhaseCounter {
    fn lifecycle<'a>(
        &'a self,
        hook: LoopLifecycleHook,
    ) -> BoxFuture<'a, Result<LoopHookDecision, String>> {
        Box::pin(async move {
            Ok(LoopHookDecision {
                payload: hook.payload,
                stop: None,
            })
        })
    }
    fn phase<'a>(&'a self, hook: LoopPhaseHook) -> BoxFuture<'a, Result<LoopHookDecision, String>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push((hook.phase, hook.result));
            Ok(LoopHookDecision {
                payload: hook.payload,
                stop: None,
            })
        })
    }
    fn continuation<'a>(
        &'a self,
        _input: LoopContinuationInput,
    ) -> BoxFuture<'a, Result<Continuation, String>> {
        Box::pin(async { Ok(Continuation::default()) })
    }
    fn stage<'a>(
        &'a self,
        _stage: LoopStage,
        _context: LoopHostContext,
        _turn_id: Option<TurnId>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

/// Run 等待人工审批再恢复：已经完成的结果型阶段钩子不得因恢复而重复触发。
///
/// 模型请求只完成一次，因此 `after(ModelRequest, Completed)` 必须恰好一次。
/// 等待不是完成；恢复也不得把同一结果再通知一遍。
// covers: AK-F-013, UC-AK-02
#[tokio::test]
async fn resume_across_approval_wait_does_not_repeat_completed_phase_hooks() {
    use agent_runtime_contracts::agent_kernel::{ResumeRunRequest, ToolExecutionMode};
    use codeagent_plugin_agent_kernel::r#loop::LoopHostContexts as _;
    use support::mocks::{intent, tool_def};

    let store = Arc::new(MemoryRunStore::new());
    let hooks = Arc::new(PhaseCounter::default());
    let contexts = Arc::new(codeagent_plugin_agent_kernel::HostContextRegistry::default());
    contexts.register(
        host_context(RunId::new("run-phase")),
        TurnId::new("turn-hooks"),
    );
    let kernel = AgentKernel::new(KernelPorts {
        model: Arc::new(MockModelPort::new(vec![
            ModelStep::text("working").with_tools(vec![intent(
                "call-a",
                "tool-a",
                serde_json::json!({"x": 1}),
            )]),
            ModelStep::text("done"),
        ])),
        tools: Arc::new(MockToolPort::new(
            vec![tool_def("tool-a", ToolExecutionMode::Exclusive)],
            binding().tool_catalog_digest,
        )),
        store: store.clone(),
        policy: Arc::new(MockPolicyService::new(
            store.clone(),
            PolicyScript::NeedApproval,
        )),
        assembler: None,
        events: None,
        spawner: None,
        hooks: Some(hooks.clone()),
        host_context: None,
        host_contexts: Some(contexts.clone()),
    });

    let handle = kernel.start(start_request("work")).await.unwrap();
    let mut revision = 0;
    for _ in 0..1000 {
        let snapshot = kernel.snapshot(handle.run_id.clone()).await.unwrap();
        if snapshot.state == RunState::WaitingExternal {
            revision = snapshot.revision;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_ne!(revision, 0, "run must reach WaitingExternal");
    let before_resume = hooks.count(Phase::ModelRequest, PhaseResult::Completed);
    assert_eq!(before_resume, 1, "the model request completed exactly once");

    kernel
        .resume(ResumeRunRequest {
            schema_version: 1,
            operation_id: OperationId::new("op-resume"),
            run_id: handle.run_id.clone(),
            expected_revision: revision,
        })
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    let after_resume = hooks.count(Phase::ModelRequest, PhaseResult::Completed);
    eprintln!(
        "[phase-replay] after(ModelRequest, Completed): before_resume={before_resume} after_resume={after_resume}"
    );
    assert_eq!(
        after_resume, 1,
        "resuming across an approval wait must not repeat a completed result hook"
    );
}

#[derive(Default)]
struct RecordingHooks {
    phases: Mutex<Vec<(Phase, Option<PhaseResult>)>>,
    lifecycle: Mutex<Vec<LoopLifecycleStage>>,
    payloads: Mutex<Vec<LoopPayload>>,
    continuation: Mutex<usize>,
    stop_before_tools: bool,
}

impl LoopHooks for RecordingHooks {
    fn lifecycle<'a>(
        &'a self,
        hook: LoopLifecycleHook,
    ) -> BoxFuture<'a, Result<LoopHookDecision, String>> {
        Box::pin(async move {
            assert_eq!(hook.payload.agent_context.agent_id.as_str(), "agent-real");
            self.lifecycle.lock().unwrap().push(hook.stage);
            Ok(LoopHookDecision {
                payload: hook.payload,
                stop: None,
            })
        })
    }

    fn phase<'a>(
        &'a self,
        mut hook: LoopPhaseHook,
    ) -> BoxFuture<'a, Result<LoopHookDecision, String>> {
        Box::pin(async move {
            self.phases.lock().unwrap().push((hook.phase, hook.result));
            self.payloads.lock().unwrap().push(hook.payload.clone());
            if hook.phase == Phase::ContextAssembly && hook.result.is_none() {
                hook.payload.prompt = Some(
                    agent_runtime_contracts::execution_and_scheduling::Prompt::text(
                        "rewritten prompt",
                    ),
                );
            }
            let stop = if self.stop_before_tools
                && hook.phase == Phase::ToolExecution
                && hook.result.is_none()
            {
                Some(StopReason::Requested("extension stopped tools".into()))
            } else {
                None
            };
            Ok(LoopHookDecision {
                payload: hook.payload,
                stop,
            })
        })
    }

    fn continuation<'a>(
        &'a self,
        _input: LoopContinuationInput,
    ) -> BoxFuture<'a, Result<Continuation, String>> {
        Box::pin(async move {
            let mut count = self.continuation.lock().unwrap();
            *count += 1;
            Ok(if *count == 1 {
                Continuation {
                    is_continue: true,
                    source: "test".into(),
                    reason: "one more round".into(),
                    input: Some("continued input".into()),
                }
            } else {
                Continuation::default()
            })
        })
    }

    fn stage<'a>(
        &'a self,
        _stage: LoopStage,
        _context: LoopHostContext,
        _turn_id: Option<TurnId>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

fn host_context(run_id: RunId) -> LoopHostContext {
    LoopHostContext {
        session_id: SessionId::from("session-real"),
        run_id,
        workspace: None,
        agent_context: Arc::new(AgentContext {
            agent_id: "agent-real".into(),
            agent_name: "Real Agent".into(),
            ..Default::default()
        }),
    }
}

fn start_request(input: &str) -> StartRunRequest {
    StartRunRequest {
        schema_version: 1,
        operation_id: OperationId::new("op-hooks"),
        turn_id: TurnId::new("turn-hooks"),
        input: input.into(),
        binding: binding(),
    }
}

async fn wait_terminal(kernel: &AgentKernel, run_id: &RunId) -> RunTerminal {
    for _ in 0..1000 {
        if let RunState::Terminated(terminal) = kernel.snapshot(run_id.clone()).await.unwrap().state
        {
            return terminal;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("Run did not terminate")
}

// covers: AK-F-003
#[tokio::test]
async fn legacy_waterfalls_receive_agent_context_and_control_continuation() {
    let store = Arc::new(MemoryRunStore::new());
    let model = Arc::new(MockModelPort::new(vec![
        ModelStep::text("first"),
        ModelStep::text("second"),
    ]));
    let tools = Arc::new(MockToolPort::new(Vec::new(), binding().tool_catalog_digest));
    let policy = Arc::new(MockPolicyService::new(store.clone(), PolicyScript::Allow));
    let hooks = Arc::new(RecordingHooks::default());
    let run_id = codeagent_plugin_agent_kernel::r#loop::run_id_for(&OperationId::new("op-hooks"));
    let kernel = AgentKernel::new(KernelPorts {
        model: model.clone(),
        tools,
        store,
        policy,
        assembler: None,
        events: None,
        spawner: None,
        hooks: Some(hooks.clone()),
        host_context: Some(host_context(run_id.clone())),
        host_contexts: None,
    });
    let handle = kernel
        .start(start_request("original prompt"))
        .await
        .unwrap();
    assert_eq!(
        wait_terminal(&kernel, &handle.run_id).await,
        RunTerminal::Completed
    );
    assert_eq!(
        model.send_count(),
        2,
        "continuation starts exactly one more model request"
    );
    assert_eq!(*hooks.continuation.lock().unwrap(), 2);
    let phases = hooks.phases.lock().unwrap();
    assert_eq!(phases[0], (Phase::ContextAssembly, None));
    assert!(phases.contains(&(Phase::ModelRequest, Some(PhaseResult::Completed))));
    // 与 v2 一致：未执行的 ToolExecution 阶段不进入 Phase waterfall 协议
    // （skip_tool_execution 只记录结果并发 After 事件，不调用前后置链）。
    assert!(!phases.contains(&(Phase::ToolExecution, Some(PhaseResult::NotExecuted))));
    assert!(
        hooks
            .lifecycle
            .lock()
            .unwrap()
            .contains(&LoopLifecycleStage::BeforeLoopEnd)
    );
}

// covers: AK-F-003, AK-F-017
#[tokio::test]
async fn legacy_stop_before_tool_execution_never_runs_the_tool() {
    let store = Arc::new(MemoryRunStore::new());
    let call = core_contracts::agent_kernel::ToolCallIntent {
        call_id: core_contracts::agent_kernel::CallId::new("call-hooks"),
        tool_name: "tool-a".into(),
        arguments: serde_json::json!({}),
    };
    let model = Arc::new(MockModelPort::new(vec![
        ModelStep::text("use tool").with_tools(vec![call]),
    ]));
    let tools = Arc::new(MockToolPort::new(Vec::new(), binding().tool_catalog_digest));
    let policy = Arc::new(MockPolicyService::new(store.clone(), PolicyScript::Allow));
    let hooks = Arc::new(RecordingHooks {
        stop_before_tools: true,
        ..Default::default()
    });
    let run_id = codeagent_plugin_agent_kernel::r#loop::run_id_for(&OperationId::new("op-hooks"));
    let kernel = AgentKernel::new(KernelPorts {
        model,
        tools: tools.clone(),
        store,
        policy,
        assembler: None,
        events: None,
        spawner: None,
        hooks: Some(hooks),
        host_context: Some(host_context(run_id)),
        host_contexts: None,
    });
    let handle = kernel.start(start_request("run a tool")).await.unwrap();
    // 扩展要求停止（StopReason::Requested）按 v2 以 Stopped 结算（内核 BudgetExceeded
    // 终态映射 Stopped＋保留原因），不是外部取消（Cancelled/Interrupted）；工具不执行。
    assert_eq!(
        wait_terminal(&kernel, &handle.run_id).await,
        RunTerminal::BudgetExceeded
    );
    assert_eq!(tools.effect_count(), 0);
}
