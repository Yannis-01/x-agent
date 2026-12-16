//! v2 vs AgentKernel 同监听器差分设施。
//!
//! 复用 v2 正本的测试替身（脚本模型＋会话/上下文服务），把同一组规范事件监听器
//! 分别挂到 v2 引擎与内核 CordisLoopHooks 投递所用的 Cordis 宿主上下文上，
//! 记录触点顺序、阶段结果、payload、stop reason、续推次数与最终回复。
#![allow(dead_code, unused_imports)]

// v2 正本测试替身（只读复用，不修改）。相对路径定位到 agent-runtime/tests/support。
#[path = "../../../agent-runtime/tests/support/loop_services.rs"]
pub mod loop_services;

use std::sync::{Arc, Mutex};

use agent_runtime_contracts::execution_and_scheduling::{
    AgentContext, Continuation, LoopOutcome, LoopPayload, Phase, PhaseResult, Prompt, StopReason,
    StopSignal,
};
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LoopContinuationWaterfall, LoopLifecycleWaterfall, LoopPhaseWaterfall, LoopStageEvent,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopContinuationInput, LoopLifecycleHook, LoopLifecycleStage, LoopPhaseHook, LoopStage,
    LoopStageNotification,
};
use cordis_plugin_sdk::{CallbackError, Listener, PluginRunContext};
use core_contracts::TurnId;

/// 一次差分运行的监听器配置：同一份配置分别作用于 v2 与内核。
#[derive(Clone, Default)]
pub struct DiffConfig {
    /// 在 ContextAssembly 前置 waterfall 覆盖 prompt。
    pub override_prompt: Option<String>,
    /// 在 BeforeLoopStart 写入的 extras 种子。
    pub seed_extras: Vec<(String, String)>,
    /// 在指定阶段后置 waterfall 设置停止信号。
    pub stop_after_phase: Option<Phase>,
    /// 停止信号来源标识。
    pub stop_source: String,
    /// 第一次续推询问要求继续。
    pub continue_first: bool,
    /// 在指定生命周期阶段返回错误。
    pub lifecycle_error: Option<LoopLifecycleStage>,
    /// 在指定阶段返回错误；true 为后置链，false 为前置链。
    pub phase_error: Option<(Phase, bool)>,
}

/// 记录型监听器捕获的触点。
#[derive(Clone, Debug)]
pub enum Touch {
    Lifecycle(LoopLifecycleStage, Option<String>),
    Phase(Phase, Option<PhaseResult>),
    Continuation,
    Stage(String),
}

/// 一次运行捕获的全部事实。
#[derive(Default)]
pub struct Recording {
    pub touches: Mutex<Vec<Touch>>,
    /// 每次生命周期触点的 extras 快照（按键排序）。
    pub lifecycle_extras: Mutex<Vec<Vec<(String, String)>>>,
    /// 每次阶段触点的 extras 快照。
    pub phase_extras: Mutex<Vec<Vec<(String, String)>>>,
    /// 生命周期触点看到的 prompt 覆盖（Some 表示该触点 payload 带 prompt）。
    pub lifecycle_prompt: Mutex<Vec<Option<String>>>,
    /// 阶段触点看到的 prompt 覆盖。
    pub phase_prompt: Mutex<Vec<Option<String>>>,
    /// 续推询问次数。
    pub continuation_count: Mutex<usize>,
    /// 阶段后置结果序列。
    pub phase_results: Mutex<Vec<(Phase, PhaseResult)>>,
    /// 最终 LoopEnd 的 outcome 与 stop_reason（来自阶段事件）。
    pub loop_end: Mutex<Option<(LoopOutcome, Option<StopReason>)>>,
    /// 触点处的 agent_context 指针地址（用于核对同一实例快照）。
    pub agent_context_ptrs: Mutex<Vec<usize>>,
}

impl Recording {
    pub fn touches(&self) -> Vec<Touch> {
        self.touches.lock().unwrap().clone()
    }
    /// 把触点序列归一化为可比较的标签：Turn 标识映射为序号。
    pub fn labels(&self) -> Vec<String> {
        self.touches
            .lock()
            .unwrap()
            .iter()
            .map(|t| match t {
                Touch::Lifecycle(stage, turn) => format!("L:{stage:?}:{turn:?}"),
                Touch::Phase(phase, result) => format!("P:{phase:?}:{result:?}"),
                Touch::Continuation => "C".to_string(),
                Touch::Stage(s) => format!("S:{s}"),
            })
            .collect()
    }
}

/// 记录型装配器：捕获交给装配的输入（核对 prompt 覆盖影响后续输入而非已提交事实）。
pub struct RecordingAssembler {
    inner: codeagent_plugin_agent_kernel::DefaultContextAssembler,
    /// 每次装配收到的输入正文，按调用顺序。
    pub inputs: Arc<Mutex<Vec<String>>>,
}

impl RecordingAssembler {
    pub fn new(store: Arc<dyn agent_runtime_contracts::agent_kernel::RunStore>) -> Self {
        Self {
            inner: codeagent_plugin_agent_kernel::DefaultContextAssembler::new(store),
            inputs: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl agent_runtime_contracts::agent_kernel::ContextAssembler for RecordingAssembler {
    fn assemble<'a>(
        &'a self,
        request: agent_runtime_contracts::agent_kernel::AssembleRequest,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<
            agent_runtime_contracts::agent_kernel::AssembledContext,
            core_contracts::agent_kernel::KernelError,
        >,
    > {
        self.inputs.lock().unwrap().push(request.input.clone());
        self.inner.assemble(request)
    }
}

fn extras_snapshot(payload: &LoopPayload) -> Vec<(String, String)> {
    payload
        .extras
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// 把同一组记录型监听器挂到宿主上下文；返回共享记录。
pub fn install_recorder(ctx: &PluginRunContext, config: DiffConfig) -> Arc<Recording> {
    let rec = Arc::new(Recording::default());

    let r = rec.clone();
    let cfg = config.clone();
    ctx.on::<LoopLifecycleWaterfall>(Listener::around(
        move |_, mut hook: LoopLifecycleHook, next| {
            let r = r.clone();
            let cfg = cfg.clone();
            Box::pin(async move {
                let turn = hook.turn_id.as_ref().map(|t| t.as_str().to_owned());
                r.touches
                    .lock()
                    .unwrap()
                    .push(Touch::Lifecycle(hook.stage, turn));
                r.lifecycle_extras
                    .lock()
                    .unwrap()
                    .push(extras_snapshot(&hook.payload));
                r.lifecycle_prompt
                    .lock()
                    .unwrap()
                    .push(hook.payload.prompt.as_ref().map(|p| p.text.clone()));
                r.agent_context_ptrs
                    .lock()
                    .unwrap()
                    .push(Arc::as_ptr(&hook.payload.agent_context) as usize);
                if hook.stage == LoopLifecycleStage::BeforeLoopStart {
                    for (k, v) in &cfg.seed_extras {
                        hook.payload.extras.insert(k.clone(), v.clone());
                    }
                }
                if cfg.lifecycle_error == Some(hook.stage) {
                    return Err(CallbackError::new("lifecycle hook rejected"));
                }
                next.run(hook).await
            })
        },
    ))
    .unwrap();

    let r = rec.clone();
    let cfg = config.clone();
    ctx.on::<LoopPhaseWaterfall>(Listener::around(move |_, mut hook: LoopPhaseHook, next| {
        let r = r.clone();
        let cfg = cfg.clone();
        Box::pin(async move {
            r.touches
                .lock()
                .unwrap()
                .push(Touch::Phase(hook.phase, hook.result));
            r.phase_extras
                .lock()
                .unwrap()
                .push(extras_snapshot(&hook.payload));
            r.phase_prompt
                .lock()
                .unwrap()
                .push(hook.payload.prompt.as_ref().map(|p| p.text.clone()));
            if let Some(result) = hook.result {
                r.phase_results.lock().unwrap().push((hook.phase, result));
            }
            if hook.phase == Phase::ContextAssembly && hook.result.is_none() {
                if let Some(text) = &cfg.override_prompt {
                    hook.payload.prompt = Some(Prompt::text(text.clone()));
                }
            }
            if cfg.stop_after_phase == Some(hook.phase) && hook.result.is_some() {
                hook.payload.stop_signal = Some(StopSignal {
                    stop_reason: StopReason::Requested(cfg.stop_source.clone()),
                    source: cfg.stop_source.clone(),
                });
            }
            if let Some((phase, after)) = cfg.phase_error {
                if hook.phase == phase && hook.result.is_some() == after {
                    return Err(CallbackError::new("phase hook rejected"));
                }
            }
            next.run(hook).await
        })
    }))
    .unwrap();

    let r = rec.clone();
    let cfg = config.clone();
    ctx.on::<LoopContinuationWaterfall>(Listener::around(
        move |_, input: LoopContinuationInput, next| {
            let r = r.clone();
            let cfg = cfg.clone();
            Box::pin(async move {
                r.touches.lock().unwrap().push(Touch::Continuation);
                *r.continuation_count.lock().unwrap() += 1;
                let count = *r.continuation_count.lock().unwrap();
                if cfg.continue_first && count == 1 {
                    return Ok(Continuation {
                        is_continue: true,
                        source: "diff".into(),
                        reason: "one more round".into(),
                        input: Some("continued input".into()),
                    });
                }
                next.run(input).await
            })
        },
    ))
    .unwrap();

    let r = rec.clone();
    ctx.on(Listener::<LoopStageEvent>::sync(move |_, notice| {
        let label = stage_label(&notice.properties.stage);
        r.touches.lock().unwrap().push(Touch::Stage(label));
        if let LoopStage::LoopEnd {
            outcome,
            stop_reason,
            ..
        } = &notice.properties.stage
        {
            *r.loop_end.lock().unwrap() = Some((outcome.clone(), stop_reason.clone()));
        }
        Ok(())
    }))
    .unwrap();

    rec
}

/// 阶段事件的归一化标签（忽略 Turn 标识与计数细节，保留结构）。
pub fn stage_label(stage: &LoopStage) -> String {
    match stage {
        LoopStage::LoopStart => "LoopStart".into(),
        LoopStage::TurnStart => "TurnStart".into(),
        LoopStage::Before(p) => format!("Before({p:?})"),
        LoopStage::After {
            phase,
            result,
            skipped,
            error,
            ..
        } => {
            format!(
                "After({phase:?},{result:?},skipped={},err={})",
                skipped.is_some(),
                error.is_some()
            )
        }
        LoopStage::TurnEnd => "TurnEnd".into(),
        LoopStage::Finalized { succeeded, .. } => format!("Finalized(succeeded={succeeded})"),
        LoopStage::LoopEnd { outcome, .. } => format!("LoopEnd({outcome:?})"),
    }
}
