//! v2 vs AgentKernel 同监听器差分（PR-A）。
//!
//! 同一组记录型监听器分别驱动 v2 正本与 AgentKernel（经生产 CordisLoopHooks 投递），
//! 比较触点顺序、阶段结果、payload、stop reason、续推次数与最终回复。

#[path = "support/loop_diff.rs"]
mod loop_diff;
#[path = "support/mod.rs"]
mod support;

use std::sync::Arc;

use agent_runtime_contracts::agent_kernel::{
    AgentRuntime, LoopFactory as KernelLoopFactory, RunState, RunTerminal, StartRunRequest,
};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentContext, InputOrigin, LoopInput, LoopLimits, LoopOutcome, Prompt, StopReason,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopFactory as V2LoopFactory, LoopHandle,
};
use codeagent_plugin_agent_kernel::r#loop::{LoopHostContext, LoopSpawner, run_id_for};
use codeagent_plugin_agent_kernel::plugin::loop_hooks::CordisLoopHooks;
use codeagent_plugin_agent_kernel::{AgentKernel, KernelPorts, MemoryRunStore};
use core_contracts::agent_kernel::{KernelError, OperationId};
use core_contracts::{CancellationToken, SessionId, TurnId};
use futures_util::future::BoxFuture;
use loop_diff::{DiffConfig, Recording, Touch, install_recorder, loop_services};
use support::binding;
use support::mocks::{MockModelPort, MockPolicyService, MockToolPort, ModelStep, PolicyScript};

/// 在 current tokio runtime 上派发内核驱动（与生产 Cordis 代次派发同口径）。
struct TokioSpawner;
impl LoopSpawner for TokioSpawner {
    fn spawn(&self, future: BoxFuture<'static, ()>) -> Result<(), KernelError> {
        tokio::runtime::Handle::current().spawn(future);
        Ok(())
    }
}

fn agent_context() -> Arc<AgentContext> {
    Arc::new(AgentContext {
        agent_id: "agent-diff".into(),
        agent_name: "Diff Agent".into(),
        ..Default::default()
    })
}

fn v2_input(agent_context: Arc<AgentContext>, limits: LoopLimits) -> LoopInput {
    LoopInput {
        is_mute: None,
        runtime_id: "rt".into(),
        session_id: "s".into(),
        agent_instance_id: "a".into(),
        submission_id: "sub".into(),
        run_id: "r".into(),
        agent_context,
        prompt: Prompt::text("hello"),
        cancellation: CancellationToken::new(),
        origin: InputOrigin::User,
        limits,
    }
}

async fn run_v2(
    config: DiffConfig,
    model: impl model_access_contracts::inference::LlmRuntimeApi + 'static,
    limits: LoopLimits,
) -> (
    Arc<Recording>,
    agent_runtime_contracts::execution_and_scheduling::LoopReport,
) {
    let (_runtime, ctx) = loop_services::model_context(model).await;
    let rec = install_recorder(&ctx, config);
    let report = codeagent_plugin_agent_runtime::DefaultLoopFactory::new()
        .with_plugin_ctx(ctx)
        .create(v2_input(agent_context(), limits))
        .unwrap()
        .run()
        .await;
    (rec, report)
}

async fn wait_terminal(
    kernel: &AgentKernel,
    run_id: &core_contracts::agent_kernel::RunId,
) -> RunTerminal {
    for _ in 0..2000 {
        if let RunState::Terminated(terminal) = kernel.snapshot(run_id.clone()).await.unwrap().state
        {
            return terminal;
        }
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    panic!("kernel run did not terminate");
}

async fn run_kernel(
    config: DiffConfig,
    steps: Vec<ModelStep>,
) -> (
    Arc<Recording>,
    RunTerminal,
    Arc<MockModelPort>,
    Arc<MockToolPort>,
) {
    let (_runtime, ctx) = loop_services::model_context(loop_services::final_answer_model()).await;
    let rec = install_recorder(&ctx, config);
    let store = Arc::new(MemoryRunStore::new());
    let model = Arc::new(MockModelPort::new(steps));
    let tools = Arc::new(MockToolPort::new(Vec::new(), binding().tool_catalog_digest));
    let policy = Arc::new(MockPolicyService::new(store.clone(), PolicyScript::Allow));
    let op = OperationId::new("op-diff");
    let run_id = run_id_for(&op);
    let kernel = AgentKernel::new(KernelPorts {
        model: model.clone(),
        tools: tools.clone(),
        store,
        policy,
        assembler: None,
        events: None,
        spawner: Some(Arc::new(TokioSpawner)),
        hooks: Some(Arc::new(CordisLoopHooks::new(ctx.clone()))),
        host_context: Some(LoopHostContext {
            session_id: SessionId::from("s"),
            run_id: run_id.clone(),
            workspace: None,
            agent_context: agent_context(),
        }),
        host_contexts: None,
    });
    let handle = kernel
        .start(StartRunRequest {
            confirmed_input: None,
            schema_version: 1,
            operation_id: op,
            turn_id: TurnId::new("turn-diff"),
            input: "hello".into(),
            binding: binding(),
        })
        .await
        .unwrap();
    let terminal = wait_terminal(&kernel, &handle.run_id).await;
    (rec, terminal, model, tools)
}

/// 诊断：打印两侧触点序列与终态，供逐项核对。
#[tokio::test]
async fn diff_diagnostic_dump() {
    let (v2rec, v2report) = run_v2(
        DiffConfig::default(),
        loop_services::final_answer_model(),
        LoopLimits::default(),
    )
    .await;
    let (krec, kterminal, _, _) =
        run_kernel(DiffConfig::default(), vec![ModelStep::text("done")]).await;
    println!("V2 labels: {:?}", v2rec.labels());
    println!(
        "V2 outcome: {:?} stop {:?}",
        v2report.outcome, v2report.stop_reason
    );
    println!("V2 loop_end: {:?}", v2rec.loop_end.lock().unwrap());
    println!("KERNEL labels: {:?}", krec.labels());
    println!("KERNEL terminal: {:?}", kterminal);
    println!("KERNEL loop_end: {:?}", krec.loop_end.lock().unwrap());
    assert_eq!(v2report.outcome, LoopOutcome::Completed);
    assert_eq!(kterminal, RunTerminal::Completed);
    assert_eq!(
        v2rec.loop_end.lock().unwrap().clone(),
        krec.loop_end.lock().unwrap().clone()
    );
}

/// item2：监听器要求停止（Requested）时，v2 与内核都应按 Stopped＋Requested 结算，
/// 而不是把 Requested 当成普通取消（Interrupted）。
#[tokio::test]
async fn diff_requested_stop_maps_to_stopped() {
    let config = DiffConfig {
        stop_after_phase: Some(
            agent_runtime_contracts::execution_and_scheduling::Phase::ModelRequest,
        ),
        stop_source: "guard".into(),
        ..Default::default()
    };
    let (v2rec, v2report) = run_v2(
        config.clone(),
        loop_services::final_answer_model(),
        LoopLimits::default(),
    )
    .await;
    let (krec, kterminal, _, _) = run_kernel(config, vec![ModelStep::text("done")]).await;
    println!(
        "V2 outcome {:?} stop {:?}",
        v2report.outcome, v2report.stop_reason
    );
    println!(
        "KERNEL terminal {:?} loop_end {:?}",
        kterminal,
        krec.loop_end.lock().unwrap()
    );
    assert_eq!(v2report.outcome, LoopOutcome::Stopped);
    assert_eq!(
        v2report.stop_reason,
        Some(StopReason::Requested("guard".into()))
    );
    let kend = krec.loop_end.lock().unwrap().clone();
    assert_eq!(
        kend,
        Some((
            LoopOutcome::Stopped,
            Some(StopReason::Requested("guard".into()))
        )),
        "kernel must preserve Requested stop, not map to Cancelled/Interrupted"
    );
}

/// item3：extras 跨 Turn 保留。续推开启第二轮后，第二轮的生命周期触点仍能看到种子 extras。
#[tokio::test]
async fn diff_extras_persist_across_turns() {
    let config = DiffConfig {
        seed_extras: vec![("seed".into(), "kept".into())],
        continue_first: true,
        ..Default::default()
    };
    let (v2rec, v2report) = run_v2(
        config.clone(),
        loop_services::final_answer_model(),
        LoopLimits::default(),
    )
    .await;
    let (krec, kterminal, model, _) = run_kernel(
        config,
        vec![ModelStep::text("done"), ModelStep::text("done")],
    )
    .await;
    println!(
        "V2 turns {} lifecycle_extras {:?}",
        v2report.turns.len(),
        v2rec.lifecycle_extras.lock().unwrap()
    );
    println!(
        "KERNEL terminal {:?} sends {} lifecycle_extras {:?}",
        kterminal,
        model.send_count(),
        krec.lifecycle_extras.lock().unwrap()
    );
    assert_eq!(v2report.turns.len(), 2);
    assert_eq!(
        model.send_count(),
        2,
        "kernel continuation opens exactly one more turn"
    );
    let v2extras = v2rec.lifecycle_extras.lock().unwrap().clone();
    let kextras = krec.lifecycle_extras.lock().unwrap().clone();
    // 种子在 BeforeLoopStart 触点处理时写入，故首个快照为空；其后每个生命周期触点
    // （含第二轮 BeforeTurnStart/AfterTurnEnd 与 BeforeLoopEnd）都保留种子。
    assert_eq!(
        v2extras, kextras,
        "extras snapshots must match between v2 and kernel"
    );
    assert!(
        kextras
            .iter()
            .skip(1)
            .all(|e| e.contains(&("seed".to_string(), "kept".to_string()))),
        "kernel extras must persist across turns"
    );
    assert!(
        kextras
            .last()
            .unwrap()
            .contains(&("seed".to_string(), "kept".to_string()))
    );
}

/// item5：AfterTurnEnd / BeforeLoopEnd / LoopEnd 各只触发一次（单轮正常完成）。
#[tokio::test]
async fn diff_terminal_touchpoints_fire_once() {
    let (v2rec, _) = run_v2(
        DiffConfig::default(),
        loop_services::final_answer_model(),
        LoopLimits::default(),
    )
    .await;
    let (krec, _, _, _) = run_kernel(DiffConfig::default(), vec![ModelStep::text("done")]).await;
    for rec in [&v2rec, &krec] {
        let touches = rec.touches();
        let after = touches.iter().filter(|t| matches!(t, Touch::Lifecycle(agent_runtime_contracts::services::execution_and_scheduling::LoopLifecycleStage::AfterTurnEnd, _))).count();
        let before_end = touches.iter().filter(|t| matches!(t, Touch::Lifecycle(agent_runtime_contracts::services::execution_and_scheduling::LoopLifecycleStage::BeforeLoopEnd, _))).count();
        let loop_end = touches
            .iter()
            .filter(|t| matches!(t, Touch::Stage(s) if s == "LoopEnd(Completed)"))
            .count();
        assert_eq!(after, 1, "AfterTurnEnd once");
        assert_eq!(before_end, 1, "BeforeLoopEnd once");
        assert_eq!(loop_end, 1, "LoopEnd once");
    }
}

/// item1：生命周期 waterfall 出错只记录对应阶段错误，不一律停止。
/// AfterTurnEnd 出错时 v2 以 Failed 结算（本轮已出错），内核不应忽略该错误。
#[tokio::test]
async fn diff_lifecycle_after_turn_error_fails_run() {
    use agent_runtime_contracts::services::execution_and_scheduling::LoopLifecycleStage;
    let config = DiffConfig {
        lifecycle_error: Some(LoopLifecycleStage::AfterTurnEnd),
        ..Default::default()
    };
    let (v2rec, v2report) = run_v2(
        config.clone(),
        loop_services::final_answer_model(),
        LoopLimits::default(),
    )
    .await;
    let (krec, kterminal, _, _) = run_kernel(config, vec![ModelStep::text("done")]).await;
    println!(
        "V2 outcome {:?} errors {:?}",
        v2report.outcome, v2report.errors
    );
    println!(
        "KERNEL terminal {:?} loop_end {:?}",
        kterminal,
        krec.loop_end.lock().unwrap()
    );
    assert_eq!(v2report.outcome, LoopOutcome::Failed);
    let kend = krec.loop_end.lock().unwrap().clone();
    assert_eq!(
        kend.map(|(o, _)| o),
        Some(LoopOutcome::Failed),
        "kernel must fail the run when AfterTurnEnd waterfall errors, not ignore it"
    );
}

/// 把触点标签归一化：Turn 标识映射为出现序号；Finalized/Continuation 的相邻顺序
/// 属架构差异（内核须先由续推决定是否继续才能定终态），归一化为同一规范顺序。
fn normalized_labels(rec: &Recording) -> Vec<String> {
    let raw = rec.labels();
    let mut turn_ordinals: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let mut out: Vec<String> = Vec::new();
    for label in raw {
        let mut label = label;
        // 替换 L:...:Some("...") 里的 turn 标识为序号。
        if let Some(pos) = label.find(":Some(\"") {
            let end = label[pos..]
                .find("\")")
                .map(|i| pos + i)
                .unwrap_or(label.len());
            let id = label[pos + 7..end].to_string();
            let next = turn_ordinals.len();
            let ord = *turn_ordinals.entry(id).or_insert(next);
            label = format!("{}:Some(#{})", &label[..pos], ord);
        }
        out.push(label);
    }
    // 规范 Finalized 与 Continuation 的相邻顺序（两侧互换视为等价）。
    let mut canon: Vec<String> = Vec::new();
    let mut i = 0;
    while i < out.len() {
        if i + 1 < out.len() && out[i] == "C" && out[i + 1].starts_with("S:Finalized") {
            canon.push(out[i + 1].clone());
            canon.push(out[i].clone());
            i += 2;
        } else {
            canon.push(out[i].clone());
            i += 1;
        }
    }
    canon
}

/// item9：触点顺序等价（归一化 Turn 标识与 Finalized/Continuation 架构差异后）。
#[tokio::test]
async fn diff_touchpoint_order_equivalent() {
    let (v2rec, _) = run_v2(
        DiffConfig::default(),
        loop_services::final_answer_model(),
        LoopLimits::default(),
    )
    .await;
    let (krec, _, _, _) = run_kernel(DiffConfig::default(), vec![ModelStep::text("done")]).await;
    assert_eq!(
        normalized_labels(&v2rec),
        normalized_labels(&krec),
        "touchpoint order must match after normalizing architectural differences"
    );
}

/// item1：阶段前置 waterfall 出错只记录对应阶段错误，本轮以 Failed 结算（v2 同）。
#[tokio::test]
async fn diff_phase_before_error_fails_run() {
    use agent_runtime_contracts::execution_and_scheduling::Phase;
    let config = DiffConfig {
        phase_error: Some((Phase::ModelRequest, false)),
        ..Default::default()
    };
    let (_v2rec, v2report) = run_v2(
        config.clone(),
        loop_services::final_answer_model(),
        LoopLimits::default(),
    )
    .await;
    let (krec, kterminal, _, _) = run_kernel(config, vec![ModelStep::text("done")]).await;
    assert_eq!(v2report.outcome, LoopOutcome::Failed);
    assert_eq!(
        v2report.errors[0].reason,
        agent_runtime_contracts::execution_and_scheduling::LoopErrorReason::BeforeHook
    );
    let kend = krec.loop_end.lock().unwrap().clone();
    assert_eq!(
        kend.map(|(o, _)| o),
        Some(LoopOutcome::Failed),
        "kernel phase before-waterfall error must fail the run"
    );
    assert_eq!(kterminal, RunTerminal::Failed);
}

/// item1：BeforeLoopStart 出错时 v2 以 Failed 结算且不开轮；内核同（Failed，0 次模型发送）。
#[tokio::test]
async fn diff_before_loop_start_error_fails_without_turn() {
    use agent_runtime_contracts::services::execution_and_scheduling::LoopLifecycleStage;
    let config = DiffConfig {
        lifecycle_error: Some(LoopLifecycleStage::BeforeLoopStart),
        ..Default::default()
    };
    let (_v2rec, v2report) = run_v2(
        config.clone(),
        loop_services::final_answer_model(),
        LoopLimits::default(),
    )
    .await;
    let (krec, kterminal, model, _) = run_kernel(config, vec![ModelStep::text("done")]).await;
    assert_eq!(v2report.outcome, LoopOutcome::Failed);
    assert_eq!(v2report.turns.len(), 0);
    let kend = krec.loop_end.lock().unwrap().clone();
    assert_eq!(kend.map(|(o, _)| o), Some(LoopOutcome::Failed));
    assert_eq!(
        model.send_count(),
        0,
        "kernel must not send a model request when BeforeLoopStart errors"
    );
    assert_eq!(kterminal, RunTerminal::Failed);
}

/// item1：BeforeLoopEnd 出错时运行结果已定，v2 保持 Completed；内核同（不改写已定终态）。
#[tokio::test]
async fn diff_before_loop_end_error_keeps_outcome() {
    use agent_runtime_contracts::services::execution_and_scheduling::LoopLifecycleStage;
    let config = DiffConfig {
        lifecycle_error: Some(LoopLifecycleStage::BeforeLoopEnd),
        ..Default::default()
    };
    let (_v2rec, v2report) = run_v2(
        config.clone(),
        loop_services::final_answer_model(),
        LoopLimits::default(),
    )
    .await;
    let (krec, kterminal, _, _) = run_kernel(config, vec![ModelStep::text("done")]).await;
    assert_eq!(v2report.outcome, LoopOutcome::Completed);
    let kend = krec.loop_end.lock().unwrap().clone();
    assert_eq!(kend.map(|(o, _)| o), Some(LoopOutcome::Completed));
    assert_eq!(kterminal, RunTerminal::Completed);
}

/// item4：prompt 覆盖被采纳后取走，后续 waterfall 不再看到它（v2 adopt_payload 同口径）。
#[tokio::test]
async fn diff_prompt_override_consumed_once() {
    let config = DiffConfig {
        override_prompt: Some("rewritten prompt".into()),
        ..Default::default()
    };
    let (v2rec, v2report) = run_v2(
        config.clone(),
        loop_services::final_answer_model(),
        LoopLimits::default(),
    )
    .await;
    let (krec, kterminal, _, _) = run_kernel(config, vec![ModelStep::text("done")]).await;
    assert_eq!(v2report.outcome, LoopOutcome::Completed);
    assert_eq!(kterminal, RunTerminal::Completed);
    // 记录快照在监听器修改之前取得：覆盖由监听器在 ContextAssembly 前置写入，
    // 采纳后即被取走，故所有后续触点 payload.prompt 均为 None（两侧一致）。
    assert!(
        v2rec
            .phase_prompt
            .lock()
            .unwrap()
            .iter()
            .all(|p| p.is_none()),
        "v2 consumes prompt override"
    );
    assert!(
        krec.phase_prompt
            .lock()
            .unwrap()
            .iter()
            .all(|p| p.is_none()),
        "kernel consumes prompt override"
    );
    assert!(
        v2rec
            .lifecycle_prompt
            .lock()
            .unwrap()
            .iter()
            .all(|p| p.is_none())
    );
    assert!(
        krec.lifecycle_prompt
            .lock()
            .unwrap()
            .iter()
            .all(|p| p.is_none())
    );
}

/// item7：续推次数与最终回复等价。第一次询问要求继续→两侧各开两轮、询问两次、完成。
#[tokio::test]
async fn diff_continuation_count_and_outcome() {
    let config = DiffConfig {
        continue_first: true,
        ..Default::default()
    };
    let (v2rec, v2report) = run_v2(
        config.clone(),
        loop_services::final_answer_model(),
        LoopLimits::default(),
    )
    .await;
    let (krec, kterminal, model, _) = run_kernel(
        config,
        vec![ModelStep::text("done"), ModelStep::text("done")],
    )
    .await;
    assert_eq!(v2report.outcome, LoopOutcome::Completed);
    assert_eq!(v2report.turns.len(), 2);
    assert_eq!(*v2rec.continuation_count.lock().unwrap(), 2);
    assert_eq!(kterminal, RunTerminal::Completed);
    assert_eq!(model.send_count(), 2);
    assert_eq!(*krec.continuation_count.lock().unwrap(), 2);
    assert_eq!(
        v2rec.loop_end.lock().unwrap().clone(),
        krec.loop_end.lock().unwrap().clone()
    );
}

/// item4（内核侧）：prompt 覆盖确实进入后续装配输入；已提交历史由存储读取，不被覆盖改写。
/// v2 侧的覆盖消费等价见 diff_prompt_override_consumed_once；v2 装配读取覆盖输入由其正本
/// tests/loop.rs（runtime_passes_prompt_parts_to_context_assembly）覆盖。
#[tokio::test]
async fn diff_prompt_override_reaches_assembly_input() {
    let (_runtime, ctx) = loop_services::model_context(loop_services::final_answer_model()).await;
    let config = DiffConfig {
        override_prompt: Some("rewritten prompt".into()),
        ..Default::default()
    };
    let _rec = install_recorder(&ctx, config);
    let store = Arc::new(MemoryRunStore::new());
    let assembler = Arc::new(loop_diff::RecordingAssembler::new(store.clone()));
    let model = Arc::new(MockModelPort::new(vec![ModelStep::text("done")]));
    let tools = Arc::new(MockToolPort::new(Vec::new(), binding().tool_catalog_digest));
    let policy = Arc::new(MockPolicyService::new(store.clone(), PolicyScript::Allow));
    let op = OperationId::new("op-diff");
    let run_id = run_id_for(&op);
    let kernel = AgentKernel::new(KernelPorts {
        model,
        tools,
        store: store.clone(),
        policy,
        assembler: Some(assembler.clone()),
        events: None,
        spawner: Some(Arc::new(TokioSpawner)),
        hooks: Some(Arc::new(CordisLoopHooks::new(ctx.clone()))),
        host_context: Some(LoopHostContext {
            session_id: SessionId::from("s"),
            run_id: run_id.clone(),
            workspace: None,
            agent_context: agent_context(),
        }),
        host_contexts: None,
    });
    let handle = kernel
        .start(StartRunRequest {
            confirmed_input: None,
            schema_version: 1,
            operation_id: op,
            turn_id: TurnId::new("turn-diff"),
            input: "original prompt".into(),
            binding: binding(),
        })
        .await
        .unwrap();
    assert_eq!(
        wait_terminal(&kernel, &handle.run_id).await,
        RunTerminal::Completed
    );
    let inputs = assembler.inputs.lock().unwrap().clone();
    assert_eq!(
        inputs,
        vec!["rewritten prompt".to_string()],
        "override must become the subsequent assembly input, not rewrite the admitted input"
    );
}

async fn wait_state(
    kernel: &AgentKernel,
    run_id: &core_contracts::agent_kernel::RunId,
    target: RunState,
) {
    for _ in 0..2000 {
        if kernel.snapshot(run_id.clone()).await.unwrap().state == target {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    panic!("kernel run did not reach {target:?}");
}

fn before_loop_start_count(rec: &Recording) -> usize {
    rec.touches().iter().filter(|t| matches!(t, Touch::Lifecycle(agent_runtime_contracts::services::execution_and_scheduling::LoopLifecycleStage::BeforeLoopStart, _))).count()
}

/// item6（内核侧，无法真差分：v2 句柄一次性、无 resume/接管）：
/// 同一逻辑 Run 被恢复（接管）时，不得重新执行有副作用的 BeforeLoopStart waterfall。
/// 经真实 Cordis 投递验证：驱动曾靠内存标志防重，重建后归零会重放；现以耐久事实
/// `RunResumed` 为准判定「非首次启动」，恢复后启动钩子保持恰好一次。
#[tokio::test]
async fn diff_resume_refires_before_loop_start_kernel_only() {
    let (_runtime, ctx) = loop_services::model_context(loop_services::final_answer_model()).await;
    let rec = install_recorder(&ctx, DiffConfig::default());
    let store = Arc::new(MemoryRunStore::new());
    let call = support::mocks::intent("call-1", "tool-a", serde_json::json!({}));
    let model = Arc::new(MockModelPort::new(vec![
        ModelStep::text("use tool").with_tools(vec![call]),
    ]));
    let tools = Arc::new(MockToolPort::new(
        vec![support::mocks::tool_def(
            "tool-a",
            agent_runtime_contracts::agent_kernel::ToolExecutionMode::Concurrent,
        )],
        binding().tool_catalog_digest,
    ));
    let policy = Arc::new(MockPolicyService::new(
        store.clone(),
        PolicyScript::NeedApproval,
    ));
    let op = OperationId::new("op-diff");
    let run_id = run_id_for(&op);
    let kernel = AgentKernel::new(KernelPorts {
        model,
        tools,
        store: store.clone(),
        policy,
        assembler: None,
        events: None,
        spawner: Some(Arc::new(TokioSpawner)),
        hooks: Some(Arc::new(CordisLoopHooks::new(ctx.clone()))),
        host_context: Some(LoopHostContext {
            session_id: SessionId::from("s"),
            run_id: run_id.clone(),
            workspace: None,
            agent_context: agent_context(),
        }),
        host_contexts: None,
    });
    let handle = kernel
        .start(StartRunRequest {
            confirmed_input: None,
            schema_version: 1,
            operation_id: op,
            turn_id: TurnId::new("turn-diff"),
            input: "hello".into(),
            binding: binding(),
        })
        .await
        .unwrap();
    wait_state(&kernel, &handle.run_id, RunState::WaitingExternal).await;
    assert_eq!(before_loop_start_count(&rec), 1);
    let snap = kernel.snapshot(handle.run_id.clone()).await.unwrap();
    kernel
        .resume(agent_runtime_contracts::agent_kernel::ResumeRunRequest {
            schema_version: 1,
            run_id: handle.run_id.clone(),
            operation_id: OperationId::new("op-resume"),
            expected_revision: snap.revision,
        })
        .await
        .unwrap();
    // 恢复会重建驱动。留出足够时间让任何重放有机会出现，然后断言它始终没有发生。
    let mut after = before_loop_start_count(&rec);
    for _ in 0..2000 {
        after = before_loop_start_count(&rec);
        if after >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    assert_eq!(
        after, 1,
        "resuming the same logical Run must not re-fire BeforeLoopStart"
    );
}
