//! `session-controller` 的 Cordis 适配入口：解析依赖并注册会话的 HTTP 路由——会话的创建与更新、
//! 工作目录切换，以及转交给 Agent Runtime 的 `prompt_async` 与 `abort`，只读的 `status`、
//! `history` 与 `children`。`children` 在请求时解析会话元数据与子代理元数据服务：后者由
//! agent-coordination 发布、挂载晚于本插件，不能在本代次构造时快照。同一 crate 还提供输入历史插件
//! `session-prompt-history`（见 [`prompt_history`]），它独立成代次、不依赖 Agent Runtime。
//! `session-prompt-history`（见 [`prompt_history`]），它独立成代次、不依赖 Agent Runtime。

use crate::api::{self, ABORT_PATH, PROMPT_ASYNC_PATH, SESSION_STATUS_PATHS};
use agent_plugin_http::{Path, Query};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use context_management_contracts::session::service::SessionMetaService;
use context_management_contracts::session::service::SessionMetaTagService;
use context_management_contracts::session::service::SessionMetaTitleService;
use context_management_contracts::session::service::{
    SessionArchiveService, SessionMetaCwdService, SessionService,
};
use core_runtime_services::http_server::{HttpServerService, RequestPrincipal};
use core_runtime_services::inspector::InspectorConfig;
use core_runtime_services::inspector::InspectorConfigService;
use core_runtime_services::public_events::PublicEventMappingService;
use core_wire::requests::prompt::{SessionAbortPath, SessionPromptAsyncPath};
use core_wire::requests::session::SessionChildrenPath;
use model_selection_contracts::services::ModelSelector;
use model_selection_contracts::{TranscriptModelSelector, TranscriptModelWriter};
use permission_contracts::{SessionPermissionModeQueryService, SessionPermissionModeSwitchService};
use std::{convert::Infallible, io, sync::Arc};
use subagent_contracts::SubagentMetadataService;
use subagent_management_contracts::SubagentCatalogService;

pub(crate) mod event_envelope;
mod factory;
mod prompt_history;
mod public_events;
pub use factory::{Activation, Factory};
pub use prompt_history::{PromptHistoryConfig, PromptHistoryPlugin};

/// Publishes the host's inspector selection before the session-controller component starts.
///
/// The inspector itself stays inert unless this component carries a port.
pub struct InspectorConfigPlugin;

impl cordis_plugin_sdk::Plugin for InspectorConfigPlugin {
    type Config = InspectorConfig;
    type Input = InspectorConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        use cordis_plugin_sdk::Service as _;
        InspectorConfigService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> cordis_plugin_sdk::InjectSpec {
        cordis_plugin_sdk::InjectSpec::none()
    }

    async fn apply(
        &self,
        context: cordis_plugin_sdk::PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context
            .provide(Arc::new(InspectorConfigService::new(*config)))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// 把会话输入、中止与状态查询接入 HTTP，并转交给 Agent Runtime。
pub struct SessionControllerPlugin;

impl cordis_plugin_sdk::Plugin for SessionControllerPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "session_controller"
    }

    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }

    /// 会话、运行时、HTTP 与工作目录服务都是必需的：缺少任何一项时路由都无法完成请求。
    fn inject(&self, _: &()) -> cordis_plugin_sdk::InjectSpec {
        cordis_plugin_sdk::InjectSpec::none()
            .require::<HttpServerService>()
            .require::<AgentRuntimeService>()
            .require::<session_state_contracts::SessionStateService>()
            .require::<SessionService>()
            // 带 `agent` 的输入按名称从子代理目录取定义；目录缺席时这类输入按不可用拒绝，
            // 其余输入照常受理。
            .optional::<SubagentCatalogService>()
            // 定义里的角色别名由选模服务按会话解析；缺席时别名按不可用拒绝。
            .optional::<ModelSelector>()
            .optional::<core_runtime_services::llm::profiles::SessionProfiles>()
            .optional::<core_runtime_services::event_scopes::EventScopesService>()
            .optional::<core_runtime_services::recovery::WorkspaceReviewService>()
            .optional::<TranscriptModelWriter>()
            .optional::<TranscriptModelSelector>()
            // 更新会话里的权限模式由权限插件切换；没有挂载时该字段按服务不可用处理。
            .optional::<SessionPermissionModeSwitchService>()
            // 创建会话的响应带当前生效的权限模式，向权限插件查询；没有挂载时省略该字段。
            .optional::<SessionPermissionModeQueryService>()
            // 更新会话里的标题由标题插件写入；没有挂载时 rename 按服务不可用处理。
            .optional::<SessionMetaTitleService>()
            // 更新会话里的标签由标签插件写入；没有挂载时该字段按服务不可用处理。
            .optional::<SessionMetaTagService>()
            // 更新会话里的归档标记由归档插件写入；没有挂载时该字段按服务不可用处理。
            .optional::<SessionArchiveService>()
            // 工作目录切换由 session-meta-cwd 插件提供。bootstrap 在会话与转录服务之后
            // 挂载它，因此这里按必选依赖声明：它缺席时本插件不激活，端点不会带病上线。
            .require::<SessionMetaCwdService>()
            // 会话元数据快照：`session.children` 从它读首个用户提示。声明为可选依赖是为了让
            // 处理请求时能按名称解析；缺席时该字段省略。
            .optional::<SessionMetaService>()
            // 子代理元数据：`session.children` 从它读子代理身份与终态。它由 agent-coordination
            // 插件发布，挂载晚于本插件，因此只在请求时解析；缺席时端点按不可用拒绝。
            .optional::<SubagentMetadataService>()
            // 传输适配器在场时登记 `session.status` 的公开投影；缺席时状态事件仍照常发布。
            .optional::<PublicEventMappingService>()
            // Inspector 只在宿主显式传入 `--inspector <port>` 时发布；缺席时本插件不启动调试服务。
            .optional::<InspectorConfigService>()
    }

    async fn apply(&self, ctx: cordis_plugin_sdk::PluginRunContext, _: &()) -> io::Result<()> {
        let sessions = ctx
            .service_snapshot::<SessionService>()
            .map_err(io::Error::other)?;
        let runtime = ctx
            .service_snapshot::<AgentRuntimeService>()
            .map_err(io::Error::other)?;
        // 目录与选模服务是可选的：缺席时只有带 `agent` 或带角色别名的输入会按不可用拒绝。
        // 会话元数据与子代理元数据不在这里快照：后者的挂载晚于本插件，`session.children` 每次
        // 请求从宿主根上下文解析，见 `api::Generation`。
        let generation = Arc::new(api::Generation::new(
            runtime,
            ctx.service_snapshot::<SubagentCatalogService>().ok(),
            ctx.service_snapshot::<ModelSelector>().ok(),
            Arc::clone(&sessions),
            ctx.context().clone(),
            ctx.cancellation(),
        ));
        let http = ctx
            .service_snapshot::<HttpServerService>()
            .map_err(io::Error::other)?;
        // 工作目录服务与 HTTP、会话服务同样是本代次的必选依赖：代次退役即随路由一起撤销。
        let cwd = ctx
            .service_snapshot::<SessionMetaCwdService>()
            .map_err(io::Error::other)?;
        let registrar = http.registrar_for(&ctx)?;
        api::queue::register(&ctx, &registrar, Arc::clone(&generation))?;
        api::session::register(
            &ctx,
            &registrar,
            Arc::clone(&sessions),
            ctx.context().clone(),
        )?;
        api::session_update::register(&ctx, &registrar, sessions, ctx.context().clone())?;
        api::cd::register(&ctx, &registrar, cwd, ctx.context().root())?;
        registrar.register(&ctx, agent_plugin_http::Method::POST, PROMPT_ASYNC_PATH, {
            let generation = Arc::clone(&generation);
            move |principal: Option<axum::extract::Extension<RequestPrincipal>>,
                  path: Path<SessionPromptAsyncPath>,
                  query: Query<core_wire::requests::prompt::SessionPromptAsyncQuery>,
                  body: axum::body::Body| {
                let generation = Arc::clone(&generation);
                async move {
                    api::prompt_async::prompt_async(
                        generation.active(),
                        principal,
                        path,
                        query,
                        body,
                    )
                    .await
                }
            }
        })?;
        registrar.register(&ctx, agent_plugin_http::Method::POST, ABORT_PATH, {
            let generation = Arc::clone(&generation);
            move |principal: Option<axum::extract::Extension<RequestPrincipal>>,
                  path: Path<SessionAbortPath>, headers: axum::http::HeaderMap| {
                let generation = Arc::clone(&generation);
                async move { api::abort::abort(generation.active(), principal, path, headers).await }
            }
        })?;
        // 只读查询没有请求体与路径参数：鉴权后的调用者直接拿到全部实例的忙闲投影。
        // v1 与 v2 各注册一次，避免 `status` 被同前缀的 `{sessionID}` 路由吞掉。
        for path in SESSION_STATUS_PATHS {
            registrar.register(&ctx, agent_plugin_http::Method::GET, path, {
                let generation = Arc::clone(&generation);
                move |principal: Option<axum::extract::Extension<RequestPrincipal>>,
                      headers: axum::http::HeaderMap| {
                    let generation = Arc::clone(&generation);
                    async move {
                        api::status::status(generation.active(), principal, headers).await
                    }
                }
            })?;
        }
        // 子代理子会话列表：v1 与 v2 各注册一次，处理相同。只读查询没有请求体，
        // 路径参数是父会话标识；查询串（directory/workspace）沿用契约但不参与筛选。
        for prefix in ["/api/v1", "/api/v2"] {
            let path = format!("{prefix}{}", api::session_children::SESSION_CHILDREN_SUFFIX);
            registrar.register(&ctx, agent_plugin_http::Method::GET, &path, {
                let generation = Arc::clone(&generation);
                move |principal: Option<axum::extract::Extension<RequestPrincipal>>,
                      path: Path<SessionChildrenPath>| {
                    let generation = Arc::clone(&generation);
                    async move {
                        api::session_children::session_children(
                            generation.active(),
                            principal,
                            path.0.session_id,
                        )
                        .await
                    }
                }
            })?;
        }

        if let Ok(registry) = ctx.service_snapshot::<PublicEventMappingService>() {
            public_events::register(&ctx, &registry)?;
        }
        // 会话状态通知与 HTTP 路由分开维护：见 `event` 模块。
        crate::event::mount(&ctx)?;
        // 实例处置的会话侧订阅者：列出目标会话并中止活动 Run，见 `instance_dispose` 模块。
        crate::instance_dispose::mount(&ctx)?;
        // 开发者 inspector：只在宿主选中端口时启动独立回环服务；未开启时无监听、无事件订阅。
        crate::inspector::mount(&ctx).await?;
        Ok(())
    }
}
