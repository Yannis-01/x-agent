//! `compact-prepare` 的 Cordis 适配入口：订阅 `agent-runtime/loop.stage` 的 `TurnStart`，
//! 并订阅 `pre/compact`、`session-management/compact/completed` 与 `session.closed`；发布 `CompactPrepareService`。
//!
//! 预备插件只经 compact 的 `generate_summary` 预生成摘要，并在 `pre/compact` 上把通过校验的
//! 预备摘要直接作为压缩结果交付；压缩边界的提交由压缩主流程完成。

use std::convert::Infallible;
use std::sync::Arc;

use agent_runtime_contracts::services::execution_and_scheduling::events::LoopStageEvent;
use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use context_management_contracts::DecisionAction;
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::session::service::{SessionClosedEvent, SessionService};
use context_management_contracts::session_management::compact::PreCompactDecision;
use context_management_contracts::session_management::service::compact::{
    CompactCompletedEvent, CompactPreCompactEvent, CompactPrepareService, CompactService,
};
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service,
};
use model_access_contracts::LlmRuntimeService;

use crate::codeagent::compact_prepare::CompactPrepare;
use crate::codeagent::event_envelope::unpack;
use crate::codeagent::session::pre_compact::register_fields;

/// 挂载失败原因：服务发布或事件订阅被拒、设置项登记失败，或设置服务不完整。
#[derive(Debug, thiserror::Error)]
pub enum CompactPreparePluginError {
    /// 无法发布服务或登记监听器。
    #[error("cannot publish or subscribe")]
    Resource(#[from] ResourceError),
    /// 设置目录与设置服务只存在一个，或查询返回「缺失」以外的错误：两者由同一个插件一起
    /// 发布，出现这种情况说明依赖状态异常，不按「没有设置服务」继续启动。
    #[error("settings registry/provider must be available together")]
    SettingsIncomplete,
    /// 设置项登记进配置目录失败。
    #[error("settings schema registration failed: {0:?}")]
    SettingsRegistration(
        #[from] configuration_and_feature_flags_contracts::settings::SettingsError,
    ),
}

/// 挂载预备摘要插件的 Cordis 插件。
pub struct CompactPreparePlugin;

impl Plugin for CompactPreparePlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = CompactPreparePluginError;

    fn name(&self) -> &str {
        CompactPrepareService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, (): &Self::Input) -> InjectSpec {
        // 预生成经 compact 的 `generate_summary`；会话、计量与模型运行时在判定时按需解析，
        // 与自动压缩插件的可选依赖一致。用户设置（自动压缩开关与阈值比例）在计算预备档位时
        // 读取，设置服务晚于本插件发布时框架会重启本插件，因此声明为可选依赖。
        InjectSpec::none()
            .require::<CompactService>()
            .optional::<SessionService>()
            .optional::<ContextTokenMeterService>()
            .optional::<LlmRuntimeService>()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsProvider>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        (): &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        // 设置服务可选：有它时预备档位叠加用户的全局配置；缺席时按进程级配置计算。读取的
        // `autoCompactEnabled` / `autoCompactThrd` 必须先登记进配置目录才会出现在生效配置
        // 里：自动压缩插件与会话插件挂载时也会登记同一份清单，重复登记是空操作。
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
            _ => return Err(CompactPreparePluginError::SettingsIncomplete),
        };
        let prepare = CompactPrepare::new(context.clone(), settings);
        context.on(Listener::<LoopStageEvent>::observer({
            let prepare = prepare.clone();
            move |_, payload| {
                let prepare = prepare.clone();
                async move {
                    prepare.on_loop_stage(&payload.properties).await;
                    Ok(())
                }
            }
        })
        .options(ListenerOptions::global()))?;
        // 预备摘要命中时在此处给出决策，`pre/compact` 事件链在本插件处结束；未命中时把入参
        // 原样交给下游订阅方。
        context.on(Listener::<CompactPreCompactEvent>::around({
            let prepare = prepare.clone();
            move |_, payload, next| {
                let prepare = prepare.clone();
                Box::pin(async move {
                    match prepare.on_pre_compact(&payload).await {
                        Some(result) => Ok(PreCompactDecision {
                            action: DecisionAction::Final,
                            custom_instructions_override: payload.custom_instructions,
                            provided_result: Some(result),
                        }),
                        None => next.run(payload).await,
                    }
                })
            }
        })
        .options(ListenerOptions::global()))?;
        context.on(Listener::<CompactCompletedEvent>::observer({
            let prepare = prepare.clone();
            move |_, args| {
                let (session_id, _) = unpack(args);
                prepare.on_compaction_completed(&session_id);
                async { Ok(()) }
            }
        })
        .options(ListenerOptions::global()))?;
        context.on(Listener::<SessionClosedEvent>::observer({
            let prepare = prepare.clone();
            move |_, envelope| {
                let (session_id, _) = unpack(envelope);
                prepare.on_session_closed(&session_id);
                async { Ok(()) }
            }
        })
        .options(ListenerOptions::global()))?;
        context.provide(Arc::new(CompactPrepareService))?;
        Ok(())
    }
}
