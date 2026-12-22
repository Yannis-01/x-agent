//! `context-recap` 的 Cordis 适配入口：把 [`ContextRecap`] 绑定进 `ContextRecapService`。
//!
//! 服务类型由共享契约层定义，本 crate 只负责生命周期：`prepare` → `inject` 声明
//! `SessionService` 依赖与可选依赖 → `apply` 装配业务实例并（按在场情况）注册配置字段、订阅
//! 会话关闭事件、注册 HTTP 端点；调用方只依赖契约层即可按 `ContextRecapService::NAME` 解析。
//!
//! 依赖口径（全部可选依赖缺席时插件照常激活，对应能力降级）：
//!
//! | 依赖 | 必选 | 缺席时的行为 |
//! | --- | --- | --- |
//! | `SessionService` | 是 | 无法激活 |
//! | `TranscriptService` | 否 | 磁盘回退不可用（返回磁盘版 no-turn） |
//! | `LlmRuntime` | 否 | 不生成回顾（`Failed`），窗口计量回退字符粗估 |
//! | `ContextTokenMeterService` | 否 | 窗口扩轮计量回退「字符数 / 4」 |
//! | `ConfigSchemaRegistry` | 否 | 不声明 `autoRecapEnabled` 字段（开关仍按默认启用） |
//! | `SettingsProvider` | 否 | 开关按默认（启用）判定，不读配置文件 |
//! | `HttpServerService` | 否 | 不注册 `/recap` 端点，服务照常提供 |
//!
//! 可选服务在 `apply` 里各取一次发布句柄；提供方重启或重新发布会重启本插件，新代次按当时的
//! 服务重新装配。
//!
//! # 会话关闭事件订阅
//!
//! 订阅 `session-management/session/next/closed`（[`SessionClosedEvent`]）触发自动离场摘要，形状：
//!
//! ```text
//! Listener::<SessionClosedEvent>::observer(|_, payload: SessionClosedPayload| {
//!     // 处理器自己读会话消息视图，然后 spawn_task 调 ContextRecap::on_session_stop：
//!     // 生成要等模型回复，绝不能在事件发布方（关闭流程）里同步等。
//! })
//! .options(ListenerOptions::global())
//! ```
//!
//! payload 只有 `session_id`，消息视图由处理器回读：会话关闭后消息视图可能已经不可读，读取失败
//! 按 `recap.skipped` 记日志并返回，不 panic、不影响关闭流程。
//!
//! **门控取舍**：订阅在 `apply` 时**无条件**挂上，`autoRecapEnabled` 的判定放在处理器
//! （[`ContextRecap::on_session_stop`]）里。这样配置变更不需要重挂订阅——事件照收、开关一关就
//! 不再生成；代价是关闭事件会多一次轻量读取（消息视图 + 配置视图）。
//!
//! # 配置
//!
//! `ConfigSchemaRegistry` 在场时登记两个配置总表条目的字段（owner 为 [`PLUGIN_NAME`]）：
//! `autoRecapEnabled`（`.cac.json` 界面组，L298，布尔，缺省 `true`）与 `language`（settings.json
//! 「UI 与展示」组，L169，**全局偏好语言**，字符串，缺省空串 = 未设置）。`language` 不是本插件
//! 私有键：它影响回复与语音听写并注入 system prompt 语言段，本插件只是它的消费者之一。
//! `SettingsProvider` 在场时把开关与偏好语言分别换成 [`WorkspaceAutoRecap`] /
//! [`WorkspaceGlobalLanguage`]（按会话 cwd 绑定工作区、逐层读值）。实现细节见
//! `codeagent::context_recap::config`。
//!
//! 回顾提示词的语言优先级：调用方 `language_override` > 偏好语言 `language` > 缺省中文。
//!
//! # 端点
//!
//! `POST /api/v2/session/{sessionID}/recap` 由 `context_recap_http` 模块注册（v1 不注册：本仓以
//! `core-openapi` 契约为准，`v1` 下没有这条路由，分歧写在那个模块的文档里）。

use std::convert::Infallible;
use std::sync::Arc;

use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use context_management_contracts::context::service::{
    ContextRecapService, ContextTokenMeterService,
};
use context_management_contracts::session::service::{SessionClosedEvent, SessionService};
use context_management_contracts::session::session::SessionClosedPayload;
use context_management_contracts::transcript::service::TranscriptService;
use cordis_plugin_sdk::{
    Context, Event, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError,
    Service, ServiceLookupError,
};
use core_contracts::SessionId;
use core_runtime_services::http_server::HttpServerService;
use model_access_contracts::services::LlmRuntime;
use model_selection_contracts::services::ModelSelector;

use crate::codeagent::context_recap::config::{
    self, FixedAutoRecap, FixedGlobalLanguage, WorkspaceAutoRecap, WorkspaceGlobalLanguage,
};
use crate::codeagent::context_recap::{ContextRecap, PLUGIN_NAME};
use crate::codeagent::event_envelope::unpack;
use context_management_contracts::EventEnvelope;

#[path = "context_recap_http.rs"]
mod context_recap_http;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_context_recap";

/// `context-recap` 插件的装配错误。
#[derive(Debug, thiserror::Error)]
pub enum ContextRecapPluginError {
    /// 服务资源发布失败。
    #[error("context-recap resource registration failed")]
    Resource(#[from] ResourceError),
    /// 必需依赖（会话服务）不可用。
    #[error("context-recap dependency unavailable")]
    Dependency(#[from] ServiceLookupError),
    /// HTTP 端点注册失败。
    #[error("context-recap http endpoint registration failed")]
    Http(#[from] std::io::Error),
}

/// `context-recap` 插件的 Cordis 入口。
pub struct ContextRecapPlugin;

impl Plugin for ContextRecapPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ContextRecapPluginError;

    fn name(&self) -> &str {
        ContextRecapService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 消息视图必选；转录、模型目录、计量、配置与 HTTP 全部可选：缺席时对应能力降级，
        // 插件照常激活。
        InjectSpec::none()
            .require::<SessionService>()
            .optional::<TranscriptService>()
            .optional::<ModelSelector>()
            .optional::<LlmRuntime>()
            .optional::<ContextTokenMeterService>()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsProvider>()
            .optional::<HttpServerService>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let session = ctx.service_snapshot::<SessionService>()?;
        let transcripts = transcript_snapshot(ctx.context());
        let catalog = catalog_snapshot(ctx.context());
        let meter = meter_snapshot(ctx.context());
        let registry = ctx.service_snapshot::<ConfigSchemaRegistry>().ok();
        register_config_fields(registry.as_deref());
        let sessions = Arc::clone(&session);
        let mut recap = ContextRecap::new(session, transcripts, catalog).with_meter(meter);
        // 选模服务在场时按会话解析主循环模型；缺席时回退模型目录的部署默认模型。
        if let Ok(selector) = ctx.service_snapshot::<ModelSelector>() {
            recap = recap.with_model_selector(selector);
        }
        match ctx.service_snapshot::<SettingsProvider>() {
            // 配置服务在场：开关与偏好语言都按会话 cwd 绑定工作区读取。
            Ok(provider) => {
                recap = recap
                    .with_auto_recap_gate(Arc::new(WorkspaceAutoRecap::new(
                        (*provider).clone(),
                        Arc::clone(&sessions),
                    )))
                    .with_global_language_gate(Arc::new(WorkspaceGlobalLanguage::new(
                        (*provider).clone(),
                        sessions,
                    )));
            }
            Err(_) => {
                // 配置服务缺席：开关按默认（启用）判定，语言回退中文。
                agent_telemetry::event!(Debug, "recap_settings_unavailable");
                tracing::debug!(
                    target: LOG_TARGET,
                    { "error.type" = "settings_read" },
                    "recap_settings_unavailable"
                );
                recap = recap
                    .with_auto_recap_gate(Arc::new(FixedAutoRecap::new(true)))
                    .with_global_language_gate(Arc::new(FixedGlobalLanguage::default()));
            }
        }
        mount_session_closed(&ctx, recap.clone())?;
        // HTTP 服务可选：没有它时插件只提供服务，不注册端点。
        if let Ok(http) = ctx.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&ctx)?;
            context_recap_http::register(&ctx, &registrar, recap.clone())?;
        }
        ctx.provide(Arc::new(ContextRecapService {
            api: Box::new(recap),
        }))?;
        Ok(())
    }
}

/// 声明 `autoRecapEnabled`：注册表缺席时什么都不做，注册失败只记 warn（不阻止插件激活——
/// 开关仍按默认值工作）。
fn register_config_fields(registry: Option<&ConfigSchemaRegistry>) {
    let Some(registry) = registry else {
        agent_telemetry::event!(Debug, "recap_settings_registry_unavailable");
        tracing::debug!(
            target: LOG_TARGET,
            owner = PLUGIN_NAME,
            key = config::AUTO_RECAP_ENABLED_KEY,
            "recap_settings_registry_unavailable"
        );
        return;
    };
    if config::register_fields(registry).is_err() {
        agent_telemetry::event!(Warn, "recap_settings_registration_failed");
        tracing::warn!(
            target: LOG_TARGET,
            owner = PLUGIN_NAME,
            key = config::AUTO_RECAP_ENABLED_KEY,
            "error.type" = "settings_registration",
            "recap_settings_registration_failed"
        );
    }
}

/// 订阅 `session-management/session/next/closed`：后台为关闭的会话生成离场摘要。
///
/// 生成放进本插件代次拥有的任务：事件发布方（关闭流程）不等模型；插件退役时任务随代次取消。
fn mount_session_closed(ctx: &PluginRunContext, recap: ContextRecap) -> Result<(), ResourceError> {
    let owner = ctx.clone();
    ctx.on(Listener::<SessionClosedEvent>::observer(
        move |_, envelope: EventEnvelope<SessionClosedPayload>| {
            let (session_id, _) = unpack(envelope);
            let owner = owner.clone();
            let recap = recap.clone();
            async move {
                start_auto_recap(&owner, recap, session_id);
                Ok(())
            }
        },
    )
    .options(ListenerOptions::global()))?;
    Ok(())
}

/// 为一次会话关闭启动后台离场摘要。
///
/// 消息视图必须在这里回读（payload 只有 `session_id`）：读不到就按 skipped 留痕返回，不影响
/// 关闭流程。
fn start_auto_recap(owner: &PluginRunContext, recap: ContextRecap, session_id: SessionId) {
    agent_telemetry::event!(
        Info,
        "recap_session_closed_received",
        session_id = session_id.as_str(),
    );
    tracing::info!(
        target: LOG_TARGET,
        session_id = session_id.as_str(),
        event = SessionClosedEvent::NAME,
        "recap_session_closed_received"
    );
    let session = match owner.service_snapshot::<SessionService>() {
        Ok(session) => session,
        Err(_) => {
            agent_telemetry::event!(
                Debug,
                "recap_generation_not_started",
                session_id = session_id.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "error.type" = "service_unavailable",
                "recap_generation_not_started"
            );
            return;
        }
    };
    let messages = match session.api.get_session_messages(&session_id, None) {
        Ok(view) => view.messages,
        Err(_) => {
            // 会话已关闭时消息视图可能读不到：只记原因码，不外溢、不 panic。
            agent_telemetry::event!(Info, "recap_skipped", session_id = session_id.as_str());
            tracing::info!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                trigger = "auto",
                reason = "session_messages_unavailable",
                "recap_skipped"
            );
            return;
        }
    };
    let generation = {
        let session_id = session_id.clone();
        async move { recap.on_session_stop(&session_id, &messages, None).await }
    };
    if owner.spawn_task(generation).is_err() {
        agent_telemetry::event!(
            Debug,
            "recap_generation_not_started",
            session_id = session_id.as_str(),
        );
        tracing::debug!(
            target: LOG_TARGET,
            session_id = session_id.as_str(),
            "recap_generation_not_started"
        );
    }
}

/// 用 `ctx.get` 取当前发布的转录服务，缺席时返回 `None`。
fn transcript_snapshot(context: &Context) -> Option<Arc<TranscriptService>> {
    let transcripts = context.get::<TranscriptService>().ok()?;
    Some(Arc::clone(transcripts.trace(context.clone()).original()))
}

/// 用 `ctx.get` 取当前发布的模型目录，缺席时返回 `None`。
fn catalog_snapshot(context: &Context) -> Option<Arc<LlmRuntime>> {
    let catalog = context.get::<LlmRuntime>().ok()?;
    Some(Arc::clone(catalog.trace(context.clone()).original()))
}

/// 用 `ctx.get` 取当前发布的 token 计量服务，缺席时返回 `None`。
fn meter_snapshot(context: &Context) -> Option<Arc<ContextTokenMeterService>> {
    let meter = context.get::<ContextTokenMeterService>().ok()?;
    Some(Arc::clone(meter.trace(context.clone()).original()))
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_recap/assembly.rs"]
mod tests;
