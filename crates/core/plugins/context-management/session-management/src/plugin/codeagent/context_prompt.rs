//! `context-prompt` 的 Cordis 适配入口：在当前运行代次发布 `ContextPromptService`，
//! 并订阅 agentloop 的 `session.start` / `turn.start` 生命周期事件。
//!
//! 服务类型由共享契约层 `core-services` 定义，本 crate 只负责生命周期：
//! `prepare` 生成运行输入 → `inject` 声明服务依赖 → `apply` 注册监听、提供服务实例；
//! 调用方只依赖 `core-services` 即可按 `ContextPromptService::NAME` 解析，不需要依赖本插件。

use std::convert::Infallible;
use std::sync::Arc;

use context_management_contracts::session_management::pending_deps::{
    SessionStartEvent, TurnStartEvent,
};
use context_management_contracts::session_management::service::context::ContextPromptService;
use context_management_contracts::session_management::service::session::SessionClosedEvent;
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service,
};

use crate::codeagent::context_prompt::ContextPrompt;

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
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        (): &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        // 业务实例持有当前代次的运行上下文，用于发布 transform 事件。
        let prompt = ContextPrompt::new(context.clone());

        // 生命周期事件由 agentloop 发布（当前尚未实现，测试直接 emit）：
        // `session.start` 初始化分段缓存会话作用域，`turn.start` 推进轮次代次。
        context.on(Listener::<SessionStartEvent>::observer({
            let prompt = prompt.clone();
            move |_, payload| {
                prompt.on_session_start(&payload.session_id, payload.source);
                async { Ok(()) }
            }
        })
        .options(ListenerOptions::global()))?;
        context.on(Listener::<TurnStartEvent>::observer({
            let prompt = prompt.clone();
            move |_, payload| {
                prompt.on_turn_start(&payload.session_id);
                async { Ok(()) }
            }
        })
        .options(ListenerOptions::global()))?;
        // 会话关闭：丢弃该会话的分段缓存（普通段、易失段快照与轮次代次）。
        context.on(Listener::<SessionClosedEvent>::observer({
            let prompt = prompt.clone();
            move |_, payload| {
                prompt.on_session_closed(&payload.session_id);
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
