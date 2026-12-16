//! `context-history-prune` 的 Cordis 适配入口。
//!
//! 订阅关系（与设计文档的差异以用户裁决为准）：
//! - `agent-runtime/loop-lifecycle` 的 `BeforeTurnStart` 阶段（[`LoopLifecycleWaterfall`]）：轮次
//!   开始前评估压力、投影裁剪旧工具结果，并把非持久化副本写回内存消息视图。该阶段在
//!   `run_context_assembly` 之前 `await`，因此随后的上下文组装天然读到投影后的消息。
//! - `session-management/compact/completed`：压缩收尾后无条件重置该会话的裁剪周期。
//! - `session-management/session/next/closed`：会话关闭时丢弃该会话的周期状态。
//!
//! 本插件把裁剪器以 [`ContextHistoryPruneService`] 发布到运行代次；调用方只依赖契约即可按
//! `ContextHistoryPruneService::NAME` 解析。

use std::convert::Infallible;
use std::sync::Arc;

use agent_runtime_contracts::TurnAdmissionScope;
use agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopLifecycleHook, LoopLifecycleStage,
};
use context_management_contracts::BoxFuture;
use context_management_contracts::EventEnvelope;
use context_management_contracts::context::context_history_prune::{
    CycleResetReason, CycleState, HistoryPruneApi, HistoryPruneResult,
};
use context_management_contracts::context::service::{
    ContextHistoryPruneService, ContextTokenMeterService,
};
use context_management_contracts::session::service::{SessionClosedEvent, SessionService};
use context_management_contracts::session_management::compact::{
    CleanupReason, CompactCompletedArgs,
};
use context_management_contracts::session_management::service::compact::CompactCompletedEvent;
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service,
    ServiceLookupError,
};
use core_contracts::{ModelRef, ModelRole, SessionId};
use model_access_contracts::ModelSelectionBackend;
use model_selection_contracts::services::model_selection::ModelSelector;

use crate::ContextServiceSnapshot;
use crate::codeagent::context_history_prune::{HistoryPruner, LOG_TARGET, PressureThresholds};
use crate::codeagent::event_envelope::unpack;

/// 挂载失败原因：服务发布或事件订阅被拒，或会话服务不可用。
#[derive(Debug, thiserror::Error)]
pub enum ContextHistoryPrunePluginError {
    /// 依赖的会话服务不可用。
    #[error("context-history-prune dependency unavailable")]
    Lookup(#[from] ServiceLookupError),
    /// 服务发布或事件订阅被拒。
    #[error("cannot publish or subscribe")]
    Resource(#[from] ResourceError),
}

/// 挂载发送前历史裁剪的 Cordis 插件。
pub struct ContextHistoryPrunePlugin;

impl Plugin for ContextHistoryPrunePlugin {
    /// 挂载配置就是阈值：bootstrap 传设计默认值，测试可注入固定阈值断言档位。
    type Config = PressureThresholds;
    type Input = PressureThresholds;
    type PrepareError = Infallible;
    type ApplyError = ContextHistoryPrunePluginError;

    fn name(&self) -> &str {
        ContextHistoryPruneService::NAME
    }

    fn prepare(&self, thresholds: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(thresholds)
    }

    fn inject(&self, _thresholds: &Self::Input) -> InjectSpec {
        // 写回内存视图必须经会话服务；计量服务可选：缺席时压力评估安全降级为原样放行，
        // 插件照常激活。计量服务须先于本插件发布（bootstrap 的 mount_context 已按此顺序挂载），
        // 晚发布会让框架重启本插件。
        InjectSpec::none()
            .require::<SessionService>()
            .optional::<ContextTokenMeterService>()
            .optional::<ModelSelector>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        thresholds: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let session = context.service_snapshot::<SessionService>()?;
        let meter = context.service_snapshot::<ContextTokenMeterService>().ok();
        // 选模服务在本插件之后才发布：按运行上下文惰性查询，不声明为注入依赖。
        let run = context.clone();
        let pruner = Arc::new(HistoryPruner::new(session, meter, *thresholds));

        // 轮次开始：waterfall 是查询语义，本插件只做投影写回，载荷原样交给下一个订阅方。
        context.on(Listener::<LoopLifecycleWaterfall>::around({
            let pruner = Arc::clone(&pruner);
            let run = run.clone();
            move |_, hook: LoopLifecycleHook, next| {
                let pruner = Arc::clone(&pruner);
                let run = run.clone();
                Box::pin(async move {
                    let selector = run.context().service_snapshot::<ModelSelector>().ok();
                    if hook.stage == LoopLifecycleStage::BeforeTurnStart {
                        // 模型只用于选择计量口径与有效窗口；解析不出来时退回未指定的模型引用，
                        // 由计量服务按默认窗口与通用粗估继续，不因此跳过本轮裁剪。
                        let model =
                            turn_start_model(&hook, selector.as_deref()).unwrap_or(ModelRef {
                                provider_id: None,
                                model_id: String::new(),
                            });
                        pruner.on_turn_start(&hook.session_id, &model).await;
                    }
                    next.run(hook).await
                })
            }
        })
        .options(ListenerOptions::global()))?;

        // 压缩收尾（成功、失败、中止各发布一次）后无条件重置裁剪周期，并带上压缩操作标识。
        context.on(Listener::<CompactCompletedEvent>::observer({
            let pruner = Arc::clone(&pruner);
            move |_, envelope: EventEnvelope<CompactCompletedArgs>| {
                let (session_id, args) = unpack(envelope);
                pruner.reset_cycle_traced(
                    &session_id,
                    reset_reason(args.reason),
                    Some(args.operation_id.as_str()),
                );
                async { Ok(()) }
            }
        })
        .options(ListenerOptions::global()))?;

        // 会话关闭：丢弃该会话的周期状态，避免进程内状态随会话数量增长。
        context.on(Listener::<SessionClosedEvent>::observer({
            let pruner = Arc::clone(&pruner);
            move |_, envelope| {
                let (session_id, _) = unpack(envelope);
                pruner.forget_session(&session_id);
                async { Ok(()) }
            }
        })
        .options(ListenerOptions::global()))?;

        context.provide(Arc::new(ContextHistoryPruneService {
            api: Box::new(PruneApi {
                pruner: Arc::clone(&pruner),
            }),
        }))?;
        tracing::debug!(
            target: LOG_TARGET,
            soft_pct = pruner.thresholds().soft(),
            hard_pct = pruner.thresholds().hard(),
            "history_prune_plugin_started"
        );
        Ok(())
    }
}

/// 轮次开始阶段的模型：优先用生命周期载荷里的快照，缺失时向选模服务查询会话当前模型。
///
/// 运行时通常不在 `agent_context.model` 里带模型（由会话选择解析），因此选模服务的
/// `current` 是真实生效模型的唯一来源；两者都拿不到时安全跳过本轮。
fn turn_start_model(
    hook: &LoopLifecycleHook,
    selector: Option<&ModelSelector>,
) -> Option<ModelRef> {
    hook.payload
        .agent_context
        .presenter
        .model
        .as_ref()
        .map(to_model_ref)
        .or_else(|| {
            selector
                .and_then(|selector| {
                    selector
                        .current(hook.session_id.as_str(), TurnAdmissionScope::Launcher)
                        .ok()
                })
                .map(|choice| choice.model)
        })
        .or_else(|| {
            // 会话没有登记选择（V2 prompt_async 建会话不写选择行）时，退回进程角色默认模型。
            selector.and_then(|selector| selector.resolve_role(ModelRole::Main, None, None).ok())
        })
}

/// 运行时模型快照 → 契约模型引用。
fn to_model_ref(model: &agent_runtime_contracts::execution_and_scheduling::ModelRef) -> ModelRef {
    ModelRef {
        provider_id: Some(model.provider.clone()),
        model_id: model.model.clone(),
    }
}

/// 压缩清理原因 → 裁剪周期重置原因。
fn reset_reason(reason: CleanupReason) -> CycleResetReason {
    match reason {
        CleanupReason::CompactCompleted => CycleResetReason::CompactCompleted,
        CleanupReason::ManualCompactCompleted => CycleResetReason::ManualCompactCompleted,
        CleanupReason::SessionReset => CycleResetReason::SessionReset,
        CleanupReason::ErrorRecovery => CycleResetReason::ErrorRecovery,
    }
}

/// 把裁剪器适配成契约业务端口。
struct PruneApi {
    pruner: Arc<HistoryPruner>,
}

impl HistoryPruneApi for PruneApi {
    fn on_turn_start<'a>(
        &'a self,
        session_id: &'a SessionId,
        model: &'a ModelRef,
    ) -> BoxFuture<'a, HistoryPruneResult> {
        Box::pin(async move { self.pruner.on_turn_start(session_id, model).await })
    }

    fn cycle_state(&self, session_id: &SessionId) -> CycleState {
        self.pruner.cycle_state(session_id)
    }

    fn reset_cycle(&self, session_id: &SessionId, reason: CycleResetReason) -> CycleState {
        self.pruner.reset_cycle(session_id, reason)
    }
}
