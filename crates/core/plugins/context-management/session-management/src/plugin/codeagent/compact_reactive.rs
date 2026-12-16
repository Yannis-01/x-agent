//! `compact-reactive` 的 Cordis 适配入口：订阅 agent-runtime 的续推询问、手动压缩 hook、
//! 轮次结束阶段与会话关闭事件，并发布 `CompactReactiveService`。
//!
//! 触发方不持有任何实现方：超限询问内只调 compact 的 `request_compaction(trigger=Reactive)`，
//! 仅响应式模式下接管手动压缩时只调 `generate_summary`，提交由压缩主流程完成。

use std::convert::Infallible;
use std::sync::Arc;

use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LoopContinuationWaterfall, LoopStageEvent,
};
use context_management_contracts::session::service::{
    SessionClosedEvent, SessionMediaService, SessionService,
};
use context_management_contracts::session_management::compact::CompactManualRequestedDecision;
use context_management_contracts::session_management::service::compact::{
    CompactManualRequestedEvent, CompactReactiveService, CompactService,
};
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service,
};
use model_access_contracts::LlmRuntimeService;

use crate::codeagent::compact_reactive::CompactReactive;
use crate::codeagent::context_persist::ContextPersist;
use crate::codeagent::event_envelope::unpack;

/// 挂载响应式压缩触发插件的 Cordis 插件。
pub struct CompactReactivePlugin;

impl Plugin for CompactReactivePlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        CompactReactiveService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, (): &Self::Input) -> InjectSpec {
        // 压缩入口在 compact 服务上；会话服务、会话媒体与模型运行时在询问到达时按需解析，
        // 任一晚于本插件发布都会让框架重启本插件，因此声明为可选依赖。
        InjectSpec::none()
            .require::<CompactService>()
            .optional::<SessionService>()
            .optional::<SessionMediaService>()
            .optional::<LlmRuntimeService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        (): &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        // 超限恢复时把工具结果落盘为会话媒体；媒体服务缺席时只靠 LLM 压缩恢复。
        let persist = context
            .service_snapshot::<SessionService>()
            .ok()
            .map(|session| {
                ContextPersist::new(context.service_snapshot::<SessionMediaService>().ok())
                    .with_session(session)
            });
        let reactive = CompactReactive::new(context.clone(), persist);
        context.on(Listener::<LoopContinuationWaterfall>::around({
            let reactive = reactive.clone();
            move |_, input, next| {
                let reactive = reactive.clone();
                Box::pin(async move {
                    // 先取下游决定：未触发、失败与中止时把它原样返回。
                    let downstream = next.run(input.clone()).await?;
                    match reactive.on_loop_continuation(input).await {
                        Some(decision) => Ok(decision),
                        None => Ok(downstream),
                    }
                })
            }
        })
        .options(ListenerOptions::global()))?;
        context.on(Listener::<CompactManualRequestedEvent>::around({
            let reactive = reactive.clone();
            move |_, args, next| {
                let reactive = reactive.clone();
                Box::pin(async move {
                    match reactive.on_manual_requested(&args).await {
                        // 未接管：把原始入参（含自定义指令）交给下游订阅方。
                        Ok(CompactManualRequestedDecision::Continue) => next.run(args).await,
                        // 接管未成功（失败或中止）：以错误结束事件，由主流程直接结束这次手动压缩。
                        Err(error) => Err(error),
                        Ok(taken) => Ok(taken),
                    }
                })
            }
        })
        .options(ListenerOptions::global()))?;
        context.on(Listener::<LoopStageEvent>::observer({
            let reactive = reactive.clone();
            move |_, payload| {
                reactive.on_loop_stage(&payload.properties);
                async { Ok(()) }
            }
        })
        .options(ListenerOptions::global()))?;
        context.on(Listener::<SessionClosedEvent>::observer({
            let reactive = reactive.clone();
            move |_, envelope| {
                let (session_id, _) = unpack(envelope);
                reactive.on_session_closed(&session_id);
                async { Ok(()) }
            }
        })
        .options(ListenerOptions::global()))?;
        context.provide(Arc::new(CompactReactiveService))?;
        Ok(())
    }
}
