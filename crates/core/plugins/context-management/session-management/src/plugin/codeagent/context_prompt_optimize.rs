//! `context-prompt-optimize` 的 Cordis 适配入口：把 `ContextPromptOptimize` 绑定进
//! `ContextPromptOptimizeService` 并发布到运行代次。
//!
//! 服务类型由共享契约层定义，本 crate 只负责生命周期：`prepare` → `inject` 声明可选依赖（模型目录、
//! 配置服务、HTTP 服务）→ `apply` 用这些依赖装配业务实例并发布服务；调用方只依赖契约层即可按
//! `ContextPromptOptimizeService::NAME` 解析，不需要依赖本插件。
//!
//! # 已接线
//!
//! - **模型目录**（`LlmRuntime`，`codeagent.model.catalog`）：可选依赖。缺席时插件照常激活，
//!   `optimize_prompt` 返回 `OptimizeError::Api`，调用方回退原输入。目录的发布、退役或重新发布
//!   都会让 Cordis 重启本插件，新代次按当时的目录重新装配。
//! - **配置服务**（`ConfigSchemaRegistry` + `SettingsProvider`）：可选依赖。注册在场时向
//!   `ConfigSchemaRegistry` 注册本插件拥有的 `promptOptimizer` 字段（重复注册按错误处理并降级为
//!   warn，不阻断服务）；`SettingsProvider` 在场时绑定工作区并把读取器交给业务实例，每次优化按
//!   `User → Additional → Project → Local → Flag` 的层序读取（后者覆盖前者），缺失/类型不符/读取
//!   失败一律回退默认值。本组件没有会话可依，无会话时以进程当前目录同时作为工作区根与工作目录。
//! - **HTTP**（`HttpServerService`）：可选依赖。在场时注册 `POST /api/v2/global/optimize-prompt`
//!   （`global.optimizePrompt`，设计稿只登记 v2，不注册 v1），随运行代次一起生效与退役；缺席时
//!   插件只提供服务槽（与会话插件的做法一致）。
//!
//! # 可观测性
//!
//! 遥测出口：tracing 结构化事件，事件名与设计稿 `prompt_optimize_*` 一致（AR-PO-07）；
//! 设计事件名 → tracing 事件名的映射表见 `crate::codeagent::context_prompt_optimize` 的模块文档。
//! 本适配器只额外记两条装配期 debug/warn：配置字段注册失败、配置工作区不可用。

use std::convert::Infallible;
use std::sync::Arc;

use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use context_management_contracts::context::service::ContextPromptOptimizeService;
use context_management_contracts::session::service::SessionService;
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, ResourceError, Service};
use core_runtime_services::http_server::HttpServerService;
use model_access_contracts::services::LlmRuntime;
use model_selection_contracts::services::ModelSelector;

use crate::codeagent::context_prompt_optimize::config::{OptimizeSettings, WorkspaceSettings};
use crate::codeagent::context_prompt_optimize::{ContextPromptOptimize, LOG_TARGET};

#[path = "context_prompt_optimize_http.rs"]
mod context_prompt_optimize_http;

/// `context-prompt-optimize` 插件的装配错误。
///
/// 与会话插件同一写法：资源发布失败与 HTTP 端点注册失败都让本次 `apply` 失败（运行代次回滚），
/// 配置服务相关的失败不在这里——它们已降级为 warn/debug，不影响服务发布。
#[derive(Debug, thiserror::Error)]
pub enum ContextPromptOptimizePluginError {
    /// 服务资源发布失败。
    #[error("context prompt optimize resource registration failed")]
    Resource(#[from] ResourceError),
    /// HTTP 端点注册失败。
    #[error("context prompt optimize http endpoint registration failed")]
    Http(#[from] std::io::Error),
}

/// 发布提示词优化服务的 Cordis 插件。
pub struct ContextPromptOptimizePlugin;

impl Plugin for ContextPromptOptimizePlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ContextPromptOptimizePluginError;

    fn name(&self) -> &str {
        ContextPromptOptimizeService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 三个依赖都按可选装配：缺席时插件仍激活，调用返回可回退的错误或使用默认配置。
        InjectSpec::none()
            .optional::<LlmRuntime>()
            .optional::<SessionService>()
            .optional::<ModelSelector>()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsProvider>()
            .optional::<HttpServerService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        register_settings_schema(&context);
        let instance = match catalog_snapshot(context.context()) {
            Some(catalog) => ContextPromptOptimize::new(catalog),
            None => ContextPromptOptimize::without_catalog(),
        };
        let instance = match settings_reader(&context).await {
            Some(settings) => instance.with_settings(settings),
            None => instance,
        };
        // 会话与选模服务都可选：请求带 `sessionId` 时用于解析工作目录与会话模型。
        let instance = match context.service_snapshot::<SessionService>() {
            Ok(session) => instance.with_session_service(session),
            Err(_) => instance,
        };
        let instance = match context.service_snapshot::<ModelSelector>() {
            Ok(selector) => instance.with_model_selector(selector),
            Err(_) => instance,
        };
        let service = Arc::new(ContextPromptOptimizeService {
            api: Box::new(instance),
        });
        // HTTP 服务可选：没有它时插件只提供服务槽，用法与会话插件一致。
        if let Ok(http) = context.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&context)?;
            context_prompt_optimize_http::register(&context, &registrar, Arc::clone(&service))?;
        }
        context.provide(service)?;
        Ok(())
    }
}

/// 向配置服务注册本插件拥有的 `promptOptimizer` 字段；配置服务缺席时跳过。
///
/// 注册失败（例如字段已被其它 owner 占用）不影响优化功能，按错误处理并降级为 warn。
fn register_settings_schema(context: &PluginRunContext) {
    let Ok(registry) = context.service_snapshot::<ConfigSchemaRegistry>() else {
        agent_telemetry::event!(Debug, "prompt_optimize_settings_registration_skipped");
        tracing::debug!(
            target: LOG_TARGET,
            reason = "registry_absent",
            "prompt_optimize_settings_registration_skipped"
        );
        return;
    };
    if crate::codeagent::context_prompt_optimize::config::register_fields(&registry).is_err() {
        agent_telemetry::event!(Warn, "prompt_optimize_settings_registration_failed");
        tracing::warn!(
            target: LOG_TARGET,
            { "error.type" = "settings_registration" },
            "prompt_optimize_settings_registration_failed"
        );
    }
}

/// 用配置服务构造配置读取器；配置服务缺席、工作区不可用或绑定失败时返回 `None`（走静态配置）。
async fn settings_reader(context: &PluginRunContext) -> Option<Arc<dyn OptimizeSettings>> {
    let Ok(provider) = context.service_snapshot::<SettingsProvider>() else {
        agent_telemetry::event!(Debug, "prompt_optimize_settings_unavailable");
        tracing::debug!(
            target: LOG_TARGET,
            reason = "provider_absent",
            "prompt_optimize_settings_unavailable"
        );
        return None;
    };
    // 本组件不绑定会话：以进程当前目录同时作为工作区根与工作目录。
    let Ok(directory) = std::env::current_dir() else {
        agent_telemetry::event!(Debug, "prompt_optimize_settings_unavailable");
        tracing::debug!(
            target: LOG_TARGET,
            reason = "workspace_unavailable",
            "prompt_optimize_settings_unavailable"
        );
        return None;
    };
    match WorkspaceSettings::bind(provider, directory).await {
        Ok(settings) => Some(Arc::new(settings) as Arc<dyn OptimizeSettings>),
        Err(_) => {
            agent_telemetry::event!(Debug, "prompt_optimize_settings_unavailable");
            tracing::debug!(
                target: LOG_TARGET,
                reason = "bind_failed",
                "error.type" = "settings_bind",
                "prompt_optimize_settings_unavailable"
            );
            None
        }
    }
}

/// 用 `ctx.get` 取当前发布的模型目录，目录缺席时返回 `None`。
///
/// `get` 返回的引用只在调用期间借用服务，这里取出同一份发布的 `Arc` 句柄交给业务实例。
fn catalog_snapshot(context: &Context) -> Option<Arc<LlmRuntime>> {
    let catalog = context.get::<LlmRuntime>().ok()?;
    Some(Arc::clone(catalog.trace(context.clone()).original()))
}
