//! `compact-auto` 的 Cordis 适配入口：订阅 agent loop 的生命周期，在 `BeforeTurnStart`
//! 等自动压缩完成后再放行，并在 Run 被受理中止时取消在途的自动压缩；订阅 `session.closed`
//! 自清；并发布 `CompactAutoService`。
//!
//! 触发方不持有任何实现方：达到阈值后只调 compact 的 `request_compaction(trigger=Auto)`。

use std::convert::Infallible;
use std::sync::Arc;

use agent_runtime_contracts::execution_and_scheduling::RunId;
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    AgentAbortingEvent, AgentLifecycle, EventEnvelope, LoopAbortingEvent, LoopLifecycleWaterfall,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopLifecycleHook, LoopLifecycleStage,
};
use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use context_management_contracts::context::service::ContextQueryResultEvent;
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::session::service::SessionClosedEvent;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session_management::service::compact::{
    CompactAutoService, CompactService,
};
use cordis_plugin_sdk::{
    Event, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service,
};
use core_contracts::TurnId;
use model_access_contracts::LlmRuntimeService;

use crate::codeagent::compact_auto::{AutoCompactConfig, CompactAuto};
use crate::codeagent::event_envelope::unpack;
use crate::codeagent::session::pre_compact::register_fields;

/// 挂载失败原因：服务发布或事件订阅被拒。
#[derive(Debug, thiserror::Error)]
pub enum CompactAutoPluginError {
    #[error("cannot publish or subscribe")]
    Resource(#[from] ResourceError),
    #[error("settings schema registration failed: {0:?}")]
    SettingsRegistration(
        #[from] configuration_and_feature_flags_contracts::settings::SettingsError,
    ),
    #[error("settings registry/provider must be available together")]
    SettingsIncomplete,
}

/// 挂载自动压缩触发插件的 Cordis 插件。
pub struct CompactAutoPlugin;

/// `BeforeTurnStart` 是唯一需要等待压缩的阶段；返回该轮的 TurnId 与所属的 Run。
fn turn_starting(hook: &LoopLifecycleHook) -> Option<(TurnId, RunId)> {
    if hook.stage != LoopLifecycleStage::BeforeTurnStart {
        return None;
    }
    Some((hook.turn_id.clone()?, hook.run_id.clone()))
}

/// 订阅一条表示「Run 已被受理中止」的生命周期通知，交给 [`CompactAuto::on_run_aborting`]。
///
/// 两种通知共用 `AgentLifecycle` 载荷：`agent.aborting` 在中止请求被受理时发布；
/// `loop.aborting` 在 Loop 正在运行时被中断（含实例立即关闭）时发布。
fn subscribe_run_aborting<E>(
    context: &PluginRunContext,
    auto: &CompactAuto,
) -> Result<(), ResourceError>
where
    E: Event<Args = EventEnvelope<AgentLifecycle>>,
{
    let auto = auto.clone();
    context
        .on(Listener::<E>::observer(move |_, envelope| {
            let (session_id, lifecycle) = unpack(envelope);
            auto.on_run_aborting(&session_id, lifecycle.run_id);
            async { Ok(()) }
        })
        .options(ListenerOptions::global()))
        .map(|_| ())
}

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
        // 触发阈值需要计量服务，触发入口在 compact 服务上；用户设置（自动压缩开关与
        // 阈值比例）每轮判定时读取，设置服务晚于本插件发布时框架会重启本插件。
        InjectSpec::none()
            .require::<ContextTokenMeterService>()
            .require::<CompactService>()
            .optional::<SessionService>()
            .optional::<LlmRuntimeService>()
            .optional::<core_runtime_services::llm::SessionModelRoutes>()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsProvider>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        // 设置服务可选：有它时登记本插件拥有的设置项（`autoCompactEnabled` / `autoCompactThrd`）
        // 并在每轮判定时读取；缺席时按进程级配置工作。
        let settings = match (
            context.service_snapshot::<ConfigSchemaRegistry>(),
            context.service_snapshot::<SettingsProvider>(),
        ) {
            (Ok(registry), Ok(provider)) => {
                register_fields(&registry)?;
                Some((*provider).clone())
            }
            (
                Err(cordis_plugin_sdk::ServiceLookupError::Missing { .. }),
                Err(cordis_plugin_sdk::ServiceLookupError::Missing { .. }),
            ) => None,
            _ => return Err(CompactAutoPluginError::SettingsIncomplete),
        };
        let auto = CompactAuto::new(context.clone(), config.clone(), settings);
        // 轮次开始的生命周期由 agent loop 等待：达到阈值时在这里完成压缩再放行，本轮
        // 随后的上下文装配读到的才是压缩后的会话。压缩失败已在业务层登记（熔断与事件），
        // 不阻断运行；载荷原样传给下一个订阅方。
        context.on(Listener::<LoopLifecycleWaterfall>::around({
            let auto = auto.clone();
            move |_, hook: LoopLifecycleHook, next| {
                let auto = auto.clone();
                Box::pin(async move {
                    if let Some((turn_id, run_id)) = turn_starting(&hook) {
                        auto.on_before_turn_start(hook.session_id.clone(), turn_id, run_id)
                            .await;
                    }
                    next.run(hook).await
                })
            }
        })
        .options(ListenerOptions::global()))?;
        // Run 被受理中止时取消它在途的自动压缩：Loop 正在 `BeforeTurnStart` 上等待这次压缩，
        // 压缩不结束，Run 的中止就停不下来。
        subscribe_run_aborting::<AgentAbortingEvent>(&context, &auto)?;
        subscribe_run_aborting::<LoopAbortingEvent>(&context, &auto)?;
        context.on(Listener::<SessionClosedEvent>::observer({
            let auto = auto.clone();
            move |_, envelope| {
                let (session_id, _) = unpack(envelope);
                auto.on_session_closed(&session_id);
                async { Ok(()) }
            }
        })
        .options(ListenerOptions::global()))?;
        // `/context` 返回前的 waterfall：补齐本插件负责的自动压缩阈值。
        context.on(Listener::<ContextQueryResultEvent>::around({
            let auto = auto.clone();
            move |_, body: serde_json::Value, next| {
                let auto = auto.clone();
                Box::pin(async move {
                    let body = auto.on_context_query(body).await;
                    next.run(body).await
                })
            }
        })
        .options(ListenerOptions::global()))?;
        context.provide(Arc::new(CompactAutoService))?;
        Ok(())
    }
}
