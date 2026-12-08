//! `compact-auto` 的 Cordis 适配入口：订阅 `agent-runtime/loop-stage` 的 `TurnStart`，
//! 并订阅 `session.closed` 自清；
//! 并发布 `CompactAutoService`。
//!
//! 触发方不持有任何实现方：达到阈值后只调 compact 的 `request_compaction(trigger=Auto)`。
// 临时：契约仓 !48 已将 Loop* 事件标记弃用、改由 events 模块承载，
// 这里沿用旧类型待 agent-runtime 事件迁移统一替换。
#![allow(deprecated)]

use std::convert::Infallible;
use std::sync::Arc;

use agent_runtime_contracts::services::execution_and_scheduling::LoopStageEvent;
use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use context_management_contracts::context::service::ContextQueryResultEvent;
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::session::service::SessionClosedEvent;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session_management::service::compact::{
    CompactAutoService, CompactService,
};
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service,
};
use model_access_contracts::LlmRuntimeService;

use crate::codeagent::compact_auto::{AutoCompactConfig, CompactAuto};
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
        //后续删除start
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
        //后续删除end
        context.on(Listener::<SessionClosedEvent>::observer({
            let auto = auto.clone();
            move |_, payload| {
                auto.on_session_closed(&payload.session_id);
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
