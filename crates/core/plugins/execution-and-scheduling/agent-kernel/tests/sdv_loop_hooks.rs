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
