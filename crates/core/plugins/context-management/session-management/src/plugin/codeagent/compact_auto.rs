//! `compact-auto` 的 Cordis 适配入口：订阅 `agent-runtime/loop-stage` 的 `TurnStart`、
//! 兼容旧 `turn.start` 事件，并订阅 `session.closed` 自清；
//! 并发布 `CompactAutoService`。
//!
//! 触发方不持有任何实现方：达到阈值后只调 compact 的 `request_compaction(trigger=Auto)`。

use std::convert::Infallible;
use std::sync::Arc;

use agent_runtime_contracts::services::execution_and_scheduling::LoopStageEvent;
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::session::service::SessionClosedEvent;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session_management::pending_deps::TurnStartEvent;
use context_management_contracts::session_management::service::compact::{
    CompactAutoService, CompactService,
};
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service,
};
use model_selection_contracts::services::ModelSelector;

use crate::codeagent::compact_auto::{AutoCompactConfig, CompactAuto};

/// 挂载失败原因：服务发布或事件订阅被拒。
#[derive(Debug, thiserror::Error)]
pub enum CompactAutoPluginError {
    #[error("cannot publish or subscribe")]
    Resource(#[from] ResourceError),
}

/// 挂载自动压缩触发插件的 Cordis 插件。
pub struct CompactAutoPlugin;

impl Plugin for CompactAutoPlugin {
    type Config = AutoCompactConfig;
    type Input = AutoCompactConfig;
    type PrepareError = Infallible;
    type ApplyError = CompactAutoPluginError;

    fn name(&self) -> &str {
        CompactAutoService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _config: &Self::Input) -> InjectSpec {
        // 触发阈值需要计量服务，触发入口在 compact 服务上。
        InjectSpec::none()
            .require::<ContextTokenMeterService>()
            .require::<CompactService>()
            .optional::<SessionService>()
            .optional::<ModelSelector>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let auto = CompactAuto::new(context.clone(), config.clone());
        context.on(Listener::<TurnStartEvent>::observer({
            let auto = auto.clone();
            move |_, payload| {
                let auto = auto.clone();
                async move {
                    auto.on_turn_start(payload).await;
                    Ok(())
                }
            }
        })
        .options(ListenerOptions::global()))?;
        context.on(Listener::<LoopStageEvent>::observer({
            let auto = auto.clone();
            move |_, payload| {
                let auto = auto.clone();
                async move {
                    auto.on_loop_stage(payload).await;
                    Ok(())
                }
            }
        })
        .options(ListenerOptions::global()))?;
        context.on(Listener::<SessionClosedEvent>::observer({
            let auto = auto.clone();
            move |_, payload| {
                auto.on_session_closed(&payload.session_id);
                async { Ok(()) }
            }
        })
        .options(ListenerOptions::global()))?;
        context.provide(Arc::new(CompactAutoService))?;
        Ok(())
    }
}
