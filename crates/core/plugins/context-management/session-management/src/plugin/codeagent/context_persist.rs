//! `context-persist` 的 Cordis 适配入口：装配 [`ContextPersist`]、注册 1 GiB 空间策略、订阅
//! `agent-runtime/loop-lifecycle` 与 `PostToolUse`，并发布 `ContextPersistService`。
//!
//! 服务类型由共享契约层定义，本 crate 只负责生命周期：`inject` 把 `SessionService` 声明为必需
//! 依赖、`SessionMediaService` 与 `ContextTokenMeterService` 声明为可选依赖 → `apply` 注册容量
//! 策略、挂载事件订阅、发布服务。调用方只依赖契约层即可按 `ContextPersistService::NAME` 解析。
//!
//! # 订阅语义
//!
//! 两个入口都调用同一份**幂等扫描**（`ContextPersist::persist_turn_results`）：以会话消息视图
//! 为结果内容的权威来源，落盘后把 `<persisted-output>` 预览消息写回视图。
//!
//! - `AfterTurnEnd`：工具结果已追加进会话，是保证生效的入口（带模型，用于每消息预算）；
//! - `PostToolUse`：尽力而为的先手，事件在本仓暂无发布方，订阅先就位。
//!
//! 监听器一律返回 `Ok(())`：解析/落盘失败只记 warn，不阻塞工具执行。

use std::convert::Infallible;
use std::sync::Arc;

use agent_runtime_contracts::TurnAdmissionScope;
use agent_runtime_contracts::execution_and_scheduling::ModelRef as AgentModelRef;
use agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopLifecycleHook, LoopLifecycleStage,
};
use context_management_contracts::SessionId;
use context_management_contracts::context::service::{
    ContextPersistService, ContextTokenMeterService,
};
use context_management_contracts::session::service::{
    SessionClosedEvent, SessionDeletedEvent, SessionMediaService, SessionService,
};
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service,
    ServiceLookupError,
};
use core_contracts::{ModelRef, ModelRole};
use hook_management_contracts::services::PostToolUseHook;
use model_access_contracts::ModelSelectionBackend;
use model_selection_contracts::services::model_selection::ModelSelector;

use crate::codeagent::context_persist::{ContextPersist, LOG_TARGET};
use crate::codeagent::event_envelope::unpack;

/// `context-persist` 的装配错误。
#[derive(Debug, thiserror::Error)]
pub enum ContextPersistPluginError {
    /// 依赖的会话服务不可用。
    #[error("context-persist dependency unavailable")]
    Lookup(#[from] ServiceLookupError),
    /// Cordis 资源登记失败。
    #[error("context-persist resource registration failed")]
    Resource(#[from] ResourceError),
}

/// `context-persist` 的 Cordis 入口。
pub struct ContextPersistPlugin;

impl Plugin for ContextPersistPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ContextPersistPluginError;

    fn name(&self) -> &str {
        ContextPersistService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 写回预览必须经会话服务；媒体与计量是可选依赖（晚发布时由框架重启本插件）。
        InjectSpec::none()
            .require::<SessionService>()
            .optional::<SessionMediaService>()
            .optional::<ContextTokenMeterService>()
            .optional::<ModelSelector>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let session = ctx.service_snapshot::<SessionService>()?;
        let media = ctx.service_snapshot::<SessionMediaService>().ok();
        let meter = ctx.service_snapshot::<ContextTokenMeterService>().ok();
        let selector = ctx.service_snapshot::<ModelSelector>().ok();
        let persist = ContextPersist::new(media).with_session(session);

        // 容量策略在装配期注册一次（注册即立即执行）。失败只降级为「落盘照常、容量不受控」，
        // 由后续每次扫描重试注册。
        if let Err(error) = persist.register_capacity_control().await {
            agent_telemetry::event!(Warn, "context_persist_capacity_control_registration_failed");
            tracing::warn!(
                target: LOG_TARGET,
                failure_stage = error.failure_stage,
                errno = error.errno.as_deref().unwrap_or("none"),
                "context_persist_capacity_control_registration_failed"
            );
        }

        mount_lifecycle(&ctx, persist.clone(), meter.clone(), selector)?;
        mount_post_tool_use(&ctx, persist.clone(), meter.clone())?;
        mount_session_cleanup(&ctx, &persist)?;
        ctx.provide(Arc::new(ContextPersistService))?;
        Ok(())
    }
}

/// 会话关闭或删除后丢弃该会话的替换状态；未打开的会话删除只发 deleted，因此两个事件都订阅。
fn mount_session_cleanup(
    ctx: &PluginRunContext,
    persist: &ContextPersist,
) -> Result<(), ResourceError> {
    let closed = persist.clone();
    ctx.on(
        Listener::<SessionClosedEvent>::observer(move |_, envelope| {
            let (session_id, _) = unpack(envelope);
            let persist = closed.clone();
            async move {
                persist.forget_session(session_id.as_str());
                Ok(())
            }
        })
        .options(ListenerOptions::global()),
    )?;
    let deleted = persist.clone();
    ctx.on(
        Listener::<SessionDeletedEvent>::observer(move |_, envelope| {
            let (session_id, _) = unpack(envelope);
            let persist = deleted.clone();
            async move {
                persist.forget_session(session_id.as_str());
                Ok(())
            }
        })
        .options(ListenerOptions::global()),
    )?;
    Ok(())
}

/// 轮次级扫描：`AfterTurnEnd` 时工具结果已进会话，是最可靠的落盘时点。
fn mount_lifecycle(
    ctx: &PluginRunContext,
    persist: ContextPersist,
    meter: Option<Arc<ContextTokenMeterService>>,
    selector: Option<Arc<ModelSelector>>,
) -> Result<(), ResourceError> {
    ctx.on(Listener::<LoopLifecycleWaterfall>::around(
        move |_ctx, hook: LoopLifecycleHook, next| {
            let persist = persist.clone();
            let meter = meter.clone();
            let selector = selector.clone();
            Box::pin(async move {
                if hook.stage == LoopLifecycleStage::AfterTurnEnd {
                    let model = persist_model(&hook, selector.as_deref());
                    let _ = persist
                        .persist_turn_results(&hook.session_id, model.as_ref(), meter.as_deref())
                        .await;
                }
                next.run(hook).await
            })
        },
    )
    .options(ListenerOptions::global()))?;
    Ok(())
}

/// `PostToolUse` 先手：事件在没有发布方时不会触发，订阅用于将来接入。
fn mount_post_tool_use(
    ctx: &PluginRunContext,
    persist: ContextPersist,
    meter: Option<Arc<ContextTokenMeterService>>,
) -> Result<(), ResourceError> {
    ctx.on(Listener::<PostToolUseHook>::observer(move |_ctx, request| {
        let persist = persist.clone();
        let meter = meter.clone();
        async move {
            let session_id = SessionId::from(request.session_id.clone());
            let _ = persist
                .persist_turn_results(&session_id, None, meter.as_deref())
                .await;
            Ok(())
        }
    })
    .options(ListenerOptions::global()))?;
    Ok(())
}

/// 轮次结束阶段可用的模型：优先载荷快照，缺失时向选模服务查询会话当前模型。
fn persist_model(hook: &LoopLifecycleHook, selector: Option<&ModelSelector>) -> Option<ModelRef> {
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
fn to_model_ref(model: &AgentModelRef) -> ModelRef {
    ModelRef {
        provider_id: Some(model.provider.clone()),
        model_id: model.model.clone(),
    }
}
