//! `session-controller` 的 Cordis 适配入口：解析依赖并注册 `prompt_async`、`abort` 与 `session_update` 路由。

use crate::api::{self, ABORT_PATH, PROMPT_ASYNC_PATH};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use codeagent_plugin_permission::contracts::services::permission::SessionPermissionModeService;
use core_runtime_services::http_server::{HttpServerService, RequestPrincipal};
use std::{convert::Infallible, io, sync::Arc};

mod factory;
pub use factory::{Activation, Factory};

/// 把会话输入与中止请求接入 HTTP，并转交给 Agent Runtime。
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

    /// 两项依赖都是必需的：缺少任何一项时两条路由都无法完成请求。
    fn inject(&self, _: &()) -> cordis_plugin_sdk::InjectSpec {
        cordis_plugin_sdk::InjectSpec::none()
            .require::<HttpServerService>()
            .require::<AgentRuntimeService>()
            // 会话更新用到会话与权限服务；没有挂载时对应请求返回服务不可用，其余路由不受影响。
            .optional::<context_management_contracts::session::service::SessionService>()
            .optional::<SessionPermissionModeService>()
    }

    async fn apply(&self, ctx: cordis_plugin_sdk::PluginRunContext, _: &()) -> io::Result<()> {
        let runtime = ctx
            .service_snapshot::<AgentRuntimeService>()
            .map_err(io::Error::other)?;
        let generation = Arc::new(api::Generation::new(
            runtime,
            ctx.context().clone(),
            ctx.cancellation(),
        ));
        let http = ctx
            .service_snapshot::<HttpServerService>()
            .map_err(io::Error::other)?;
        let registrar = http.registrar_for(&ctx)?;
        registrar.register(&ctx, agent_plugin_http::Method::POST, PROMPT_ASYNC_PATH, {
            let generation = Arc::clone(&generation);
            move |principal: Option<axum::extract::Extension<RequestPrincipal>>,
                  path: axum::extract::Path<String>,
                  query: axum::extract::Query<
                core_wire::requests::prompt::SessionPromptAsyncQuery,
            >,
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
                  path: axum::extract::Path<String>| {
                let generation = Arc::clone(&generation);
                async move { api::abort::abort(generation.active(), principal, path).await }
            }
        })?;
        for path in api::UPDATE_PATHS {
            registrar.register(&ctx, agent_plugin_http::Method::PATCH, path, {
                let generation = Arc::clone(&generation);
                move |principal: Option<axum::extract::Extension<RequestPrincipal>>,
                      path: axum::extract::Path<String>,
                      body: axum::body::Body| {
                    let generation = Arc::clone(&generation);
                    async move {
                        api::session_update::session_update(
                            generation.active(),
                            principal,
                            path,
                            body,
                        )
                        .await
                    }
                }
            })?;
        }
        Ok(())
    }
}
