//! `context-prompt` 的 Cordis 适配入口：在当前运行代次发布 `ContextPromptService`，
//! 并订阅 `session.start` 与 agent-runtime 的 `loop.stage`（`TurnStart`）生命周期事件。
//!
//! 服务类型由共享契约层 `core-services` 定义，本 crate 只负责生命周期：
//! `prepare` 生成运行输入 → `inject` 声明服务依赖 → `apply` 注册监听、提供服务实例；
//! 调用方只依赖 `core-services` 即可按 `ContextPromptService::NAME` 解析，不需要依赖本插件。

use std::convert::Infallible;
use std::sync::Arc;

use agent_runtime_contracts::services::execution_and_scheduling::events::{
    EventEnvelope, LoopStageEvent,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopStage, LoopStageNotification,
};
use context_management_contracts::SessionStartEvent;
use context_management_contracts::context::service::ContextPromptService;
use context_management_contracts::session::service::SessionClosedEvent;
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service,
};

use crate::codeagent::context_prompt::ContextPrompt;
use crate::codeagent::event_envelope::unpack;

/// 挂载系统提示词组装服务的 Cordis 插件。
pub struct ContextPromptPlugin;

impl Plugin for ContextPromptPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        ContextPromptService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, (): &Self::Input) -> InjectSpec {
        // 组装时才发布 transform 事件，因此提示词服务可以先发布。
        // 环境信息段经运行上下文读会话工作目录。
        // 会话服务声明为可选依赖，缺席时段落按 `unknown` 渲染，不影响组装。
        InjectSpec::none()
            .optional::<context_management_contracts::session::service::SessionService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        (): &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        // 业务实例持有当前代次的运行上下文，用于发布 transform 事件。
        let prompt = ContextPrompt::new(context.clone());

        // 生命周期事件：`session.start` 初始化分段缓存会话作用域（agentloop 尚未发布，
        // 测试直接 emit），`loop.stage` 的 `TurnStart` 推进轮次代次。
        context.on(Listener::<SessionStartEvent>::observer({
            let prompt = prompt.clone();
            move |_, payload| {
                prompt.on_session_start(&payload.session_id, payload.source);
                async { Ok(()) }
            }
        })
        .options(ListenerOptions::global()))?;
        context.on(Listener::<LoopStageEvent>::observer({
            let prompt = prompt.clone();
            move |_, envelope: EventEnvelope<LoopStageNotification>| {
                let payload = envelope.properties;
                if payload.stage == LoopStage::TurnStart {
                    prompt.on_turn_start(&payload.session_id);
                }
                async { Ok(()) }
            }
        })
        .options(ListenerOptions::global()))?;
        // 会话关闭：丢弃该会话的分段缓存（普通段、易失段快照与轮次代次）。
        context.on(Listener::<SessionClosedEvent>::observer({
            let prompt = prompt.clone();
            move |_, envelope| {
                let (session_id, _) = unpack(envelope);
                prompt.on_session_closed(&session_id);
                async { Ok(()) }
            }
        })
        .options(ListenerOptions::global()))?;

        context.provide(Arc::new(ContextPromptService {
            api: Box::new(prompt),
        }))?;
        Ok(())
    }
}
