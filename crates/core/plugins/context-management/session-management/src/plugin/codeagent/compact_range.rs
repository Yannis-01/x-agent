//! `compact-range` 的 Cordis 适配入口：登记引用状态、消息适配器、guidance 段与工具。
//!
//! 业务实现见 `src/codeagent/compact_range/`。开关关闭（设计稿 `compressRangeEnabled`
//! 默认关）时只发布服务，不登记适配器 / 段落 / 工具，模型完全看不到该能力。
//!
//! 全部接入方式都是反向注册或事件订阅：`context` 的消息适配器登记表、`context-prompt` 的
//! 段落登记、工具运行时的工具注册、会话生命周期事件——`context` 不依赖本插件。

use std::sync::Arc;

use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use context_management_contracts::ToolCatalogService;
use context_management_contracts::context::message_adapter::{
    MessageAdapterRegistration, MessageAdapterService,
};
use context_management_contracts::context::service::ContextPromptService;
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::session::service::{
    SessionClosedEvent, SessionCreatedEvent, SessionDeletedEvent, SessionMetaService,
    SessionService, SessionStateRestoredEvent,
};
use context_management_contracts::session_management::service::compact::CompactRangeService;
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service,
};
use tool_execution_contracts::{
    ToolCatalog, ToolRegistrationOptions, ToolRegistrationOwner, ToolRuntimeService, ToolSourceId,
};

use crate::codeagent::compact_range::CompactRange;
use crate::codeagent::compact_range::config::{CompactRangeMode, read_enabled_from_settings};
use crate::codeagent::compact_range::guidance::guidance_section;
use crate::codeagent::compact_range::message_id::{MESSAGE_ID_ADAPTER_NAME, MessageIdAdapter};
use crate::codeagent::compact_range::state::RangeState;
use crate::codeagent::event_envelope::unpack;
use crate::codeagent::session::pre_compact::register_fields;
use model_selection_contracts::services::ModelSelector;

pub use crate::codeagent::compact_range::config::CompactRangeConfig;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_compact_range";

/// 挂载 `compact-range` 的 Cordis 插件。
pub struct CompactRangePlugin;

impl Plugin for CompactRangePlugin {
    type Config = CompactRangeConfig;
    type Input = CompactRangeConfig;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        CompactRangeService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 会话是区间替换的写入方；其余三项都可缺席：缺席时对应能力只降级，插件仍激活。
        InjectSpec::none()
            .require::<SessionService>()
            .optional::<MessageAdapterService>()
            .optional::<ContextPromptService>()
            .optional::<ContextTokenMeterService>()
            .optional::<SessionMetaService>()
            .optional::<context_management_contracts::session::service::SessionViewLogService>()
            .optional::<ToolCatalogService>()
            .optional::<ModelSelector>()
            .optional::<ToolRuntimeService>()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsProvider>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let state = Arc::new(RangeState::default());
        let range = Arc::new(CompactRange::new(context.clone(), Arc::clone(&state)));
        context
            .provide(Arc::new(CompactRangeService))
            .map_err(std::io::Error::other)?;
        // 显式禁用（杀开关 / 显式关闭）不能被用户设置覆盖；未配置时才读用户设置（缺省关闭）。
        let enabled = match config.mode {
            CompactRangeMode::Disabled => false,
            CompactRangeMode::Enabled => true,
            CompactRangeMode::Default => enabled_from_settings(&context).await,
        };
        // 插件随会话作用域反复装配，禁用状态每次装配都成立：不逐次记日志。
        if !enabled {
            return Ok(());
        }
        subscribe_lifecycle(&context, &range)?;
        register_message_adapter(&context, &state)?;
        register_guidance(&context)?;
        register_tool(&context, config, &range).map_err(std::io::Error::other)?;
        Ok(())
    }
}

/// 读取用户设置里的 `compressRangeEnabled`：两个设置服务都缺席时按进程级开关工作。
async fn enabled_from_settings(context: &PluginRunContext) -> bool {
    let (Ok(registry), Ok(settings)) = (
        context.service_snapshot::<ConfigSchemaRegistry>(),
        context.service_snapshot::<SettingsProvider>(),
    ) else {
        return false;
    };
    if register_fields(&registry).is_err() {
        agent_telemetry::event!(Warn, "compress_range_settings_registration_failed");
        tracing::warn!(
            target: LOG_TARGET,
            { "error.type" = "settings_registration" },
            "compress_range_settings_registration_failed"
        );
        return false;
    }
    let Ok(directory) = std::env::current_dir() else {
        return false;
    };
    read_enabled_from_settings(&settings, &directory)
        .await
        .unwrap_or(false)
}

/// 订阅会话生命周期：创建 / 恢复后重建引用映射，关闭后移除状态。
fn subscribe_lifecycle(
    context: &PluginRunContext,
    range: &Arc<CompactRange>,
) -> Result<(), std::io::Error> {
    // 创建与恢复各订阅一次：事件类型不同，不能共用同一个 listener 类型。
    let created_range = Arc::clone(range);
    context
        .on(
            Listener::<SessionCreatedEvent>::observer(move |_, envelope| {
                let (session_id, _) = unpack(envelope);
                let range = Arc::clone(&created_range);
                async move {
                    range.rebuild_session(&session_id).await;
                    Ok(())
                }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(std::io::Error::other)?;
    let restored_range = Arc::clone(range);
    context
        .on(
            Listener::<SessionStateRestoredEvent>::observer(move |_, envelope| {
                let (session_id, _) = unpack(envelope);
                let range = Arc::clone(&restored_range);
                async move {
                    range.rebuild_session(&session_id).await;
                    Ok(())
                }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(std::io::Error::other)?;
    let closed_range = Arc::clone(range);
    context
        .on(
            Listener::<SessionClosedEvent>::observer(move |_, envelope| {
                let (session_id, _) = unpack(envelope);
                closed_range.reset_session(&session_id);
                async { Ok(()) }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(std::io::Error::other)?;
    let deleted_range = Arc::clone(range);
    context
        .on(
            Listener::<SessionDeletedEvent>::observer(move |_, envelope| {
                let (session_id, _) = unpack(envelope);
                deleted_range.forget_session(&session_id);
                async { Ok(()) }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(std::io::Error::other)?;
    Ok(())
}

/// 登记消息 id 适配器；登记表缺席时只记日志（功能降级为模型看不到 msg-N）。
fn register_message_adapter(
    context: &PluginRunContext,
    state: &Arc<RangeState>,
) -> Result<(), std::io::Error> {
    let Ok(service) = context.service_snapshot::<MessageAdapterService>() else {
        agent_telemetry::event!(Warn, "message_adapter_hook_absent");
        tracing::warn!(
            target: LOG_TARGET,
            error_type = "service_unavailable",
            "message_adapter_hook_absent"
        );
        return Ok(());
    };
    let api: Arc<dyn MessageAdapterRegistration> = Arc::clone(&service.api);
    api.register(
        MESSAGE_ID_ADAPTER_NAME.to_owned(),
        Arc::new(MessageIdAdapter::new(Arc::clone(state))),
    );
    let registered = Arc::clone(&api);
    context
        .defer("compact-range-message-id", move || async move {
            registered.unregister(MESSAGE_ID_ADAPTER_NAME);
            Ok::<(), ResourceError>(())
        })
        .map_err(std::io::Error::other)?;
    Ok(())
}

/// 注册系统提示词 guidance 段；提示词服务缺席时只记日志。
fn register_guidance(context: &PluginRunContext) -> Result<(), std::io::Error> {
    let Ok(service) = context.service_snapshot::<ContextPromptService>() else {
        agent_telemetry::event!(Warn, "compress_range_guidance_not_registered");
        tracing::warn!(
            target: LOG_TARGET,
            error_type = "service_unavailable",
            "compress_range_guidance_not_registered"
        );
        return Ok(());
    };
    let Ok(handle) = service.api.register_section(guidance_section()) else {
        agent_telemetry::event!(Warn, "compress_range_guidance_not_registered");
        tracing::warn!(
            target: LOG_TARGET,
            error_type = "already_registered",
            "compress_range_guidance_not_registered"
        );
        return Ok(());
    };
    context
        .defer("compact-range-guidance", move || async move {
            if service.api.unregister_section(handle).is_err() {
                agent_telemetry::event!(Warn, "compress_range_guidance_unregister_failed");
                tracing::warn!(
                    target: LOG_TARGET,
                    { "error.type" = "section_unregister" },
                    "compress_range_guidance_unregister_failed"
                );
            }
            Ok::<(), ResourceError>(())
        })
        .map_err(std::io::Error::other)?;
    Ok(())
}

/// 注册 `range-compress` 工具；工具运行时或作用域缺席时只降级、不失败。
fn register_tool(
    context: &PluginRunContext,
    config: &CompactRangeConfig,
    range: &Arc<CompactRange>,
) -> Result<(), tool_execution_contracts::ToolRuntimeError> {
    let (Ok(runtime), Some(scope)) = (
        context.service_snapshot::<ToolRuntimeService>(),
        config.tool_scope.clone(),
    ) else {
        agent_telemetry::event!(Info, "range_compress_tool_not_registered");
        tracing::info!(
            target: LOG_TARGET,
            plugin_name = CompactRangeService::NAME,
            error_type = "service_unavailable",
            "range_compress_tool_not_registered"
        );
        return Ok(());
    };
    let definition = range.definition()?;
    let options = ToolRegistrationOptions::new(
        ToolRegistrationOwner::new(),
        ToolSourceId::new(crate::PLUGIN_ID)?,
    );
    let registration = runtime.register(&scope, definition, options)?;
    context
        .defer("compact-range-tool", move || async move {
            runtime.unregister(&registration)?;
            Ok::<(), tool_execution_contracts::ToolRuntimeError>(())
        })
        .map_err(|_| tool_execution_contracts::ToolRuntimeError::Unavailable)?;
    Ok(())
}
