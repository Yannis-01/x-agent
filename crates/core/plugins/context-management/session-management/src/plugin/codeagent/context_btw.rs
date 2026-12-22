//! `context-btw` 的 Cordis 适配入口：把 [`ContextBtw`] 绑定进 `ContextBtwService` 并发布到运行代次。
//!
//! 服务类型由共享契约层定义，本 crate 只负责生命周期：`prepare` → `inject` 声明可选依赖 →
//! `apply` 装配业务实例、按在场情况注册 HTTP 端点并发布服务；调用方只依赖契约层即可按
//! `ContextBtwService::NAME` 解析。
//!
//! # 依赖口径
//!
//! 三个依赖全部**可选**：旁路提问是可降级能力，缺一件只降级对应行为，插件照常激活并发布服务。
//!
//! | 依赖 | 缺席时的行为 |
//! | --- | --- |
//! | `ContextService`（请求上下文） | 端点返回 404；业务接口按「会话不可用」 |
//! | `LlmRuntimeService`（模型运行时） | 旁路返回「无回复」，不 panic |
//! | `HttpServerService` | 只发布服务，不注册 `/side-question` 端点 |
//! | `SettingsProvider` / `SettingsWriter`（配置通道） | `btwUseCount` 只作进程内计数，不写 `~/.cac.json` |
//!
//! 依赖声明为可选而不是必选，是因为 Cordis 只在 `apply` 时解析一次：把模型运行时写成必选会让
//! 插件在模型服务晚发布的装配顺序里卡住，而旁路恰好是「没有模型也能存在」的能力。
//!
//! # 端点
//!
//! `POST /api/v2/session/{sessionID}/side-question` 由 `context_btw_http` 模块注册。只注册 v2：
//! 本仓以 `core-openapi` 契约为准，`src/v1` 下没有这条路由。

use std::convert::Infallible;
use std::sync::Arc;

use configuration_and_feature_flags_contracts::services::{
    ConfigSchemaRegistry, SettingsProvider, SettingsWriter,
};
use context_management_contracts::context::service::{ContextBtwService, ContextService};
use context_management_contracts::session::service::{
    SessionClosedEvent, SessionDeletedEvent, SessionService,
};
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, ResourceError, Service,
};
use core_runtime_services::http_server::HttpServerService;
use model_access_contracts::LlmRuntimeService;

use crate::codeagent::context_btw::{ContextBtw, use_count_registration};
use crate::codeagent::event_envelope::unpack;

#[path = "context_btw_http.rs"]
mod context_btw_http;

/// `context-btw` 插件的装配错误。
#[derive(Debug, thiserror::Error)]
pub enum ContextBtwPluginError {
    /// 服务资源发布失败。
    #[error("context-btw resource registration failed")]
    Resource(#[from] ResourceError),
    /// HTTP 端点注册失败。
    #[error("context-btw http endpoint registration failed")]
    Http(#[from] std::io::Error),
}

/// `context-btw` 插件的 Cordis 入口。
pub struct ContextBtwPlugin;

impl Plugin for ContextBtwPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ContextBtwPluginError;

    fn name(&self) -> &str {
        ContextBtwService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .optional::<ContextService>()
            .optional::<SessionService>()
            .optional::<LlmRuntimeService>()
            .optional::<HttpServerService>()
            .optional::<SettingsProvider>()
            .optional::<SettingsWriter>()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        // 登记 `btwUseCount`：配置模块只返回登记过的字段，写入也按所有者校验。
        if let Ok(registry) = ctx.service_snapshot::<ConfigSchemaRegistry>() {
            if registry.register_fields(use_count_registration()).is_err() {
                agent_telemetry::event!(Warn, "btwUseCount declaration was not registered");
                tracing::warn!(
                    { "error.type" = "settings_registration" },
                    "btwUseCount declaration was not registered"
                );
            }
        }
        // 业务实例持有本代次：模型与上下文服务在调用时解析，缺席按能力降级。
        let btw = ContextBtw::new(ctx.clone());
        mount_session_cleanup(&ctx, &btw)?;
        // HTTP 服务可选：没有它时只发布服务，不注册端点。
        if let Ok(http) = ctx.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&ctx)?;
            context_btw_http::register(&ctx, &registrar, btw.clone())?;
        }
        ctx.provide(Arc::new(ContextBtwService { api: Box::new(btw) }))?;
        Ok(())
    }
}

/// 会话关闭或删除后丢弃旁路问答缓存。
fn mount_session_cleanup(ctx: &PluginRunContext, btw: &ContextBtw) -> Result<(), ResourceError> {
    let closed = btw.clone();
    ctx.on(
        Listener::<SessionClosedEvent>::observer(move |_, envelope| {
            let (session_id, _) = unpack(envelope);
            let btw = closed.clone();
            async move {
                btw.forget_session(&session_id);
                Ok(())
            }
        })
        .options(ListenerOptions::global()),
    )?;
    let deleted = btw.clone();
    ctx.on(
        Listener::<SessionDeletedEvent>::observer(move |_, envelope| {
            let (session_id, _) = unpack(envelope);
            let btw = deleted.clone();
            async move {
                btw.forget_session(&session_id);
                Ok(())
            }
        })
        .options(ListenerOptions::global()),
    )?;
    Ok(())
}
