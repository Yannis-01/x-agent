//! `context-prompt-suggestion` 的 Cordis 适配入口：把 [`ContextPromptSuggestion`] 绑定进
//! `ContextPromptSuggestionService` 并发布到运行代次，同时注册 HTTP 端点与配置声明。
//!
//! 服务类型由共享契约层定义，本 crate 只负责生命周期：`prepare` → `inject` 声明依赖 →
//! `apply` 组装业务实例并 `provide`；调用方只依赖 `core-services` 即可按
//! `ContextPromptSuggestionService::NAME` 解析。
//!
//! 依赖分必需与可选：
//!
//! - 必需 `SessionService`：消息视图是门控与上下文的唯一来源；
//! - 可选 `LlmRuntime`（`codeagent.model.catalog`）：缺席时插件照常激活，只是生成请求返回
//!   模型不可用；
//! - 可选 `ConfigSchemaRegistry`：在场时把本插件拥有的 `promptSuggestionEnabled` 声明注册进
//!   配置服务；
//! - 可选 `SettingsProvider`：在场时按会话 cwd 读取该字段，作为第二层开关；
//! - 可选 `SessionPermissionModeQueryService`（`codeagent.permission.session_mode.query`）：
//!   在场时提供计划模式门控；
//! - 可选 `HttpServerService`：在场时注册 `POST /api/v2/session/{session_id}/suggestion`。
//!
//! 可选依赖都在 `apply` 里解析一次；任一发布、退役或重新发布时 Cordis 会重启本插件，新代次
//! 按当时发布的服务重新装配。
//!
//! TODO(route): AR-PSG-07 的三条入口里，本插件已落地服务实例与 HTTP 端点；CLI stop-hook
//! 与 SDK headless 直推两条路径不在本次实现范围。

use std::convert::Infallible;
use std::sync::Arc;

use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use context_management_contracts::context::service::ContextPromptSuggestionService;
use context_management_contracts::session::service::SessionService;
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, ResourceError, Service};
use core_runtime_services::http_server::HttpServerService;
use model_access_contracts::services::LlmRuntime;
use model_selection_contracts::services::ModelSelector;
use permission_contracts::SessionPermissionModeQueryService;

use crate::codeagent::context_prompt_suggestion::ContextPromptSuggestion;
use crate::codeagent::context_prompt_suggestion::settings::{WorkspaceSettings, registration};

#[path = "context_prompt_suggestion_http.rs"]
mod context_prompt_suggestion_http;

/// `context-prompt-suggestion` 插件的装配错误。
#[derive(Debug, thiserror::Error)]
pub enum ContextPromptSuggestionPluginError {
    /// 服务资源发布失败。
    #[error("context-prompt-suggestion resource registration failed")]
    Resource(#[from] ResourceError),
    /// 必需依赖（会话服务）不可用。
    #[error("context-prompt-suggestion dependency unavailable")]
    Dependency(#[from] cordis_plugin_sdk::ServiceLookupError),
    /// 配置字段声明注册失败。
    #[error("context-prompt-suggestion settings schema registration failed")]
    Settings,
    /// HTTP 端点注册失败。
    #[error("context-prompt-suggestion http endpoint registration failed")]
    Http(#[from] std::io::Error),
}

/// `context-prompt-suggestion` 插件的 Cordis 入口。
pub struct ContextPromptSuggestionPlugin;

impl Plugin for ContextPromptSuggestionPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ContextPromptSuggestionPluginError;

    fn name(&self) -> &str {
        ContextPromptSuggestionService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 消息视图是门控与上下文的唯一来源；其余依赖都可选，缺席时按各自回退语义处理。
        InjectSpec::none()
            .require::<SessionService>()
            .optional::<LlmRuntime>()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsProvider>()
            .optional::<SessionPermissionModeQueryService>()
            .optional::<ModelSelector>()
            .optional::<HttpServerService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let session = context.service_snapshot::<SessionService>()?;
        let suggestion = match catalog_snapshot(context.context()) {
            Some(catalog) => ContextPromptSuggestion::new(session, catalog),
            None => ContextPromptSuggestion::without_catalog(session),
        };
        // 配置声明与读取器各自独立：注册表只声明字段，提供者只提供读取入口。
        if let Ok(registry) = context.service_snapshot::<ConfigSchemaRegistry>() {
            registry
                .register_fields(registration())
                .map_err(|_| ContextPromptSuggestionPluginError::Settings)?;
        }
        let suggestion = match context.service_snapshot::<SettingsProvider>() {
            Ok(provider) => suggestion.with_settings(Arc::new(WorkspaceSettings::new(provider))),
            Err(_) => suggestion,
        };
        // 权限模式查询服务缺席时插件照常激活，只是没有计划模式门控。
        let suggestion = match context.service_snapshot::<SessionPermissionModeQueryService>() {
            Ok(query) => suggestion.with_permission_mode_query(query),
            Err(_) => suggestion,
        };
        // 选模服务缺席时回退模型目录的部署默认模型。
        let suggestion = match context.service_snapshot::<ModelSelector>() {
            Ok(selector) => suggestion.with_model_selector(selector),
            Err(_) => suggestion,
        };
        let suggestion = Arc::new(ContextPromptSuggestionService {
            api: Box::new(suggestion),
        });
        // HTTP 服务可选：没有它时插件只提供进程内服务。
        if let Ok(http) = context.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&context)?;
            context_prompt_suggestion_http::register(
                &context,
                &registrar,
                Arc::clone(&suggestion),
            )?;
        }
        context.provide(suggestion)?;
        Ok(())
    }
}

/// 用 `ctx.get` 取当前发布的模型目录，目录缺席时返回 `None`。
///
/// `get` 返回的引用只在调用期间借用服务，这里取出同一份发布的 `Arc` 句柄交给业务实例。
fn catalog_snapshot(context: &Context) -> Option<Arc<LlmRuntime>> {
    let catalog = context.get::<LlmRuntime>().ok()?;
    Some(Arc::clone(catalog.trace(context.clone()).original()))
}
