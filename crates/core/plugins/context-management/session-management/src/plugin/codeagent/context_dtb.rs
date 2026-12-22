//! `context-dtb` 的 Cordis 适配入口：三个事件入口注入动态工具预算指引，并发布
//! `ContextDtbService`。
//!
//! 接线（用户裁决，不用 hook-management 事件）：
//! - `session-management/session/created`：[`SessionCreatedEvent`] → 会话启动指引（创建参数带 `agentId` 即子代理，
//!   合并注入）；
//! - `loop-lifecycle` 的 `BeforeLoopStart`：用户输入 → 重置工具窗口并注入初始策略；
//! - `loop-lifecycle` 的 `AfterTurnEnd`：工具循环轮结束（设计里的 PostToolUse 事件点）→
//!   wave batching 计数后按阈值表注入阶段提醒。
//! - `session-management/session/state-restored`：[`SessionStateRestoredEvent`] → 恢复会话前清掉陈旧状态（不注入）。
//!
//! 指引以 `dtb_guidance` 子类型的附件消息写入会话（[`GuidanceInjector`]），由 context-attachments
//! 的序列化服务转成给模型的文本；配置按 settings.json → 本地 `~/.cac.json` → 云端
//! `/function/query` → 默认值逐字段合并，其中云端层因设计契约要素缺失而**未接线**
//! （`BLOCKED(design)`，见 `codeagent::context_dtb` 模块文档）。

use std::convert::Infallible;
use std::sync::Arc;

use agent_runtime_contracts::execution_and_scheduling::ToolResult;
use agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopLifecycleHook, LoopLifecycleStage,
};
use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use configuration_and_feature_flags_contracts::settings::{
    ConfigRead, FieldSpec, Registration, WorkspaceBinding,
};
use context_management_contracts::context::context_dtb::DynamicTurnConfig;
use context_management_contracts::context::service::{
    ContextAttachmentsService, ContextDtbService,
};
use context_management_contracts::session::SessionCreatedPayload;
use context_management_contracts::session::service::{
    SessionClosedEvent, SessionCreatedEvent, SessionService, SessionStateRestoredEvent,
};
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service,
    ServiceLookupError,
};
use serde_json::Value;

use crate::codeagent::context_dtb::{
    CONFIG_OBJECT_KEY, ContextDtb, GuidanceInjector, LOG_TARGET, read_local_cache,
    register_guidance_serializer, resolve_config, settings_patch,
};
use crate::codeagent::event_envelope::unpack;
use context_management_contracts::EventEnvelope;

/// 配置项的登记方标识（配置服务按它区分模块）。
const REGISTRANT: &str = "context_dtb";

/// 创建参数里标记子代理的键（子代理会话由协调插件以该参数透传）。
const AGENT_ID_PARAM: &str = "agentId";

/// `context-dtb` 插件的 Cordis 入口。
pub struct ContextDtbPlugin;

impl Plugin for ContextDtbPlugin {
    type Config = DynamicTurnConfig;
    type Input = DynamicTurnConfig;
    type PrepareError = Infallible;
    type ApplyError = ContextDtbPluginError;

    fn name(&self) -> &str {
        ContextDtbService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 指引写成会话消息：会话服务必选；附件序列化服务、配置服务可选——缺席时分别降级为
        // 「指引不进模型」与「只用本地缓存 + 默认值」。
        InjectSpec::none()
            .require::<SessionService>()
            .optional::<ContextAttachmentsService>()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsProvider>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        configured: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let config = resolve_runtime_config(&context, *configured).await;
        let dtb = Arc::new(ContextDtb::with_default_ports(config));
        let session = context.service_snapshot::<SessionService>()?;
        let injector = Arc::new(GuidanceInjector::new(session));
        if let Ok(attachments) = context.service_snapshot::<ContextAttachmentsService>() {
            if register_guidance_serializer(&attachments).is_err() {
                agent_telemetry::event!(Warn, "dtb_guidance_serializer_registration_failed");
                tracing::warn!(
                    target: LOG_TARGET,
                    { "error.type" = "serializer_registration" },
                    "dtb_guidance_serializer_registration_failed"
                );
            }
        } else {
            // 附件序列化服务缺席时 guidance 写进会话也不会发给模型：功能降级，不阻断挂载。
            agent_telemetry::event!(Warn, "dtb_attachment_service_absent");
            tracing::warn!(
                target: LOG_TARGET,
                "dtb_attachment_service_absent"
            );
        }

        mount_session_created(&context, &dtb, &injector)?;
        mount_session_restored(&context, &dtb)?;
        mount_loop_lifecycle(&context, &dtb, &injector)?;
        mount_session_closed(&context, &dtb)?;
        context.provide(Arc::new(ContextDtbService))?;
        Ok(())
    }
}

/// 挂载失败原因。
#[derive(Debug, thiserror::Error)]
pub enum ContextDtbPluginError {
    /// 依赖的会话服务不可用。
    #[error("context-dtb dependency unavailable")]
    Lookup(#[from] ServiceLookupError),
    /// 服务发布或事件订阅被拒。
    #[error("cannot publish or subscribe")]
    Resource(#[from] ResourceError),
}

/// 订阅 `session-management/session/created`：会话创建后注入指引；`params.agentId` 存在即子代理会话。
fn mount_session_created(
    context: &PluginRunContext,
    dtb: &Arc<ContextDtb>,
    injector: &Arc<GuidanceInjector>,
) -> Result<(), ResourceError> {
    context.on(Listener::<SessionCreatedEvent>::observer({
        let dtb = Arc::clone(dtb);
        let injector = Arc::clone(injector);
        move |_ctx, envelope: EventEnvelope<SessionCreatedPayload>| {
            let (session_id, payload) = unpack(envelope);
            let dtb = Arc::clone(&dtb);
            let injector = Arc::clone(&injector);
            async move {
                let agent_id = payload
                    .params
                    .get(AGENT_ID_PARAM)
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned);
                let guidance = dtb.on_session_created(&session_id, agent_id.as_deref());
                if let Some(guidance) = guidance {
                    injector.inject(&session_id, &guidance).await;
                }
                Ok(())
            }
        }
    })
    .options(ListenerOptions::global()))?;
    Ok(())
}

/// 订阅 `session-management/session/state-restored`：恢复会话前清掉陈旧状态，不注入指引。
fn mount_session_restored(
    context: &PluginRunContext,
    dtb: &Arc<ContextDtb>,
) -> Result<(), ResourceError> {
    context.on(Listener::<SessionStateRestoredEvent>::observer({
        let dtb = Arc::clone(dtb);
        move |_ctx, envelope| {
            let (session_id, _) = unpack(envelope);
            dtb.on_session_restored(&session_id);
            async { Ok(()) }
        }
    })
    .options(ListenerOptions::global()))?;
    Ok(())
}

/// 订阅 `loop-lifecycle`：用户输入与工具循环轮结束。
fn mount_loop_lifecycle(
    context: &PluginRunContext,
    dtb: &Arc<ContextDtb>,
    injector: &Arc<GuidanceInjector>,
) -> Result<(), ResourceError> {
    context.on(Listener::<LoopLifecycleWaterfall>::around({
        let dtb = Arc::clone(dtb);
        let injector = Arc::clone(injector);
        move |_, hook: LoopLifecycleHook, next| {
            let dtb = Arc::clone(&dtb);
            let injector = Arc::clone(&injector);
            Box::pin(async move {
                if !dtb.enabled() {
                    return next.run(hook).await;
                }
                let run = hook.run_id.as_str();
                let guidance = match hook.stage {
                    LoopLifecycleStage::BeforeLoopStart => dtb.start_run(
                        &hook.session_id,
                        run,
                        hook.payload.agent_context.parent_agent_id.is_some(),
                    ),
                    LoopLifecycleStage::AfterTurnEnd => {
                        let turn = &hook.payload.turn;
                        // 运行时按调用顺序返回整批结果。列表不齐时只统计波次，避免误配任务。
                        let paired = turn.tool_calls.len() == turn.tool_results.len();
                        let results = turn.tool_calls.iter().zip(&turn.tool_results).filter_map(
                            |(name, result)| match result {
                                ToolResult::Completed(data)
                                    if paired && !data.is_error && !data.truncated =>
                                {
                                    Some((name.as_str(), data.structured.as_ref()?))
                                }
                                _ => None,
                            },
                        );
                        dtb.on_run_turn(&hook.session_id, run, &turn.tool_calls, results)
                    }
                    LoopLifecycleStage::BeforeLoopEnd => {
                        dtb.end_run(&hook.session_id, run);
                        None
                    }
                    LoopLifecycleStage::BeforeTurnStart => None,
                };
                if let Some(guidance) = guidance {
                    injector.inject(&hook.session_id, &guidance).await;
                }
                next.run(hook).await
            })
        }
    })
    .options(ListenerOptions::global()))?;
    Ok(())
}

/// 订阅会话关闭：丢弃该会话的轮次与波次状态。
fn mount_session_closed(
    context: &PluginRunContext,
    dtb: &Arc<ContextDtb>,
) -> Result<(), ResourceError> {
    context.on(Listener::<SessionClosedEvent>::observer({
        let dtb = Arc::clone(dtb);
        move |_ctx, envelope| {
            let (session_id, _) = unpack(envelope);
            dtb.forget_session(&session_id);
            async { Ok(()) }
        }
    })
    .options(ListenerOptions::global()))?;
    Ok(())
}

/// 合并配置：settings.json（配置服务）→ 本地 `~/.cac.json` → 挂载方给的默认值。
///
/// 设计层链里 settings.json 与 `.cac.json` 之间还有云端 `/function/query` 一层，因契约要素
/// 缺失未接线（`BLOCKED(design)`）；任一层读取失败只记 warn 并按「该层缺失」处理。
async fn resolve_runtime_config(
    context: &PluginRunContext,
    defaults: DynamicTurnConfig,
) -> DynamicTurnConfig {
    if let Ok(registry) = context.service_snapshot::<ConfigSchemaRegistry>() {
        register_config_fields(&registry);
    }
    let mut layers = Vec::new();
    // 设置服务缺席（精简装配）或没有任何用户配置时按默认值，属于装配的正常流程，不记日志。
    match context.service_snapshot::<SettingsProvider>() {
        Ok(provider) => match read_settings_patch(&provider).await {
            Ok(Some(patch)) if !patch.is_empty() => layers.push(patch),
            Ok(_) => {}
            Err(error) => {
                agent_telemetry::event!(Warn, "dtb_settings_read_failed");
                tracing::warn!(
                    target: LOG_TARGET,
                    error,
                    "dtb_settings_read_failed"
                )
            }
        },
        Err(_) => {}
    }
    let cache = read_local_cache();
    if !cache.is_empty() {
        layers.push(cache);
    }
    resolve_config(defaults, &layers)
}

/// 在配置服务里登记 DQB 的配置项；登记失败只意味着读不到这些项。
fn register_config_fields(registry: &ConfigSchemaRegistry) {
    let registration = Registration::new(
        REGISTRANT,
        [FieldSpec::object(CONFIG_OBJECT_KEY).properties([
            FieldSpec::boolean("enabled"),
            FieldSpec::integer("initialBudget"),
            FieldSpec::integer("additionalBudget"),
        ])],
    );
    if registry.register_fields(registration).is_err() {
        agent_telemetry::event!(Warn, "dtb_config_registration_failed");
        tracing::warn!(target: LOG_TARGET, { "error.type" = "settings_registration" }, "dtb_config_registration_failed");
    }
}

/// 从配置服务读取生效配置里的 DQB 补丁。
async fn read_settings_patch(
    provider: &SettingsProvider,
) -> Result<Option<crate::codeagent::context_dtb::DynamicTurnConfigPatch>, String> {
    let directory = std::env::current_dir().map_err(|error| error.to_string())?;
    let workspace = provider
        .bind_workspace(WorkspaceBinding {
            root: directory.clone(),
            directory,
            enabled_sources: None,
            flag_document: None,
        })
        .await
        .map_err(|error| error.to_string())?;
    let read = provider
        .read_config(&workspace, None)
        .await
        .map_err(|error| error.to_string())?;
    let ConfigRead::Workspace(view) = read else {
        return Ok(None);
    };
    let effective: Value =
        serde_json::to_value(&view.effective).map_err(|error| error.to_string())?;
    Ok(Some(settings_patch(&effective)))
}
