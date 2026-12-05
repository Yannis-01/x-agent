//! `session-controller` 的 Cordis 适配入口：解析依赖并注册会话的 HTTP 路由——会话的增删查读，
//! 以及转交给 Agent Runtime 的 `prompt_async` 与 `abort`。

use crate::api::{self, ABORT_PATH, PROMPT_ASYNC_PATH, SESSION_STATUS_PATH};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use agent_runtime_events::{SessionStateChangedEvent, SessionStatusEvent};
use context_management_contracts::session::service::SessionService;
use cordis_plugin_sdk::Listener;
use core_runtime_services::http_server::{HttpServerService, RequestPrincipal};
use core_wire::events::session::{
    EventSessionStatus, EventSessionStatusProperties, EventSessionStatusType, SessionStatus,
    SessionStatusBusy, SessionStatusBusyType, SessionStatusIdle, SessionStatusIdleType,
    SessionStatusRequiresAction, SessionStatusRequiresActionDetails,
    SessionStatusRequiresActionType,
};
use std::{
    convert::Infallible,
    io,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

mod factory;
pub use factory::{Activation, Factory};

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

    /// 三项依赖都是必需的：缺少任何一项时路由都无法完成请求。
    fn inject(&self, _: &()) -> cordis_plugin_sdk::InjectSpec {
        cordis_plugin_sdk::InjectSpec::none()
            .require::<HttpServerService>()
            .require::<AgentRuntimeService>()
            .require::<SessionService>()
    }

    async fn apply(&self, ctx: cordis_plugin_sdk::PluginRunContext, _: &()) -> io::Result<()> {
        let sessions = ctx
            .service_snapshot::<SessionService>()
            .map_err(io::Error::other)?;
        let runtime = ctx
            .service_snapshot::<AgentRuntimeService>()
            .map_err(io::Error::other)?;
        let generation = Arc::new(api::Generation::new(runtime, ctx.cancellation()));
        let http = ctx
            .service_snapshot::<HttpServerService>()
            .map_err(io::Error::other)?;
        let registrar = http.registrar_for(&ctx)?;
        api::session::register(&ctx, &registrar, sessions)?;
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
        // 只读查询没有请求体与路径参数：鉴权后的调用者直接拿到全部实例的忙闲投影。
        registrar.register(&ctx, agent_plugin_http::Method::GET, SESSION_STATUS_PATH, {
            let generation = Arc::clone(&generation);
            move |principal: Option<axum::extract::Extension<RequestPrincipal>>| {
                let generation = Arc::clone(&generation);
                async move { api::status::status(generation.active(), principal).await }
            }
        })?;

        // 监听会话状态变化，转成 session.status 通知。
        let status_seq = Arc::new(AtomicU64::new(0));
        let emitter = ctx.clone();
        let _status_listener = ctx
            .on(Listener::<SessionStateChangedEvent>::sync(
                move |_, payload| {
                    use core_wire::events::session::EventSessionStateChangedPropertiesState;
                    let status = match payload.properties.state {
                        EventSessionStateChangedPropertiesState::Idle => {
                            SessionStatus::Idle(SessionStatusIdle {
                                field_type: SessionStatusIdleType::Idle,
                                running_subagents: None,
                            })
                        }
                        EventSessionStateChangedPropertiesState::Running => {
                            SessionStatus::Busy(SessionStatusBusy {
                                field_type: SessionStatusBusyType::Busy,
                            })
                        }
                        EventSessionStateChangedPropertiesState::RequiresAction => {
                            SessionStatus::RequiresAction(SessionStatusRequiresAction {
                                field_type: SessionStatusRequiresActionType::RequiresAction,
                                details: SessionStatusRequiresActionDetails {
                                    tool_name: String::new(),
                                    action_description: String::new(),
                                    tool_use_id: String::new(),
                                    request_id: String::new(),
                                    input: None,
                                },
                            })
                        }
                    };
                    let session_id = payload.properties.session_id.clone();
                    let id = format!(
                        "evt_{}_{}",
                        session_id,
                        status_seq.fetch_add(1, Ordering::Relaxed)
                    );
                    let _ = emitter.emit::<SessionStatusEvent>(EventSessionStatus {
                        id,
                        field_type: EventSessionStatusType::SessionStatus,
                        properties: EventSessionStatusProperties {
                            session_id,
                            status,
                            permission_mode: None,
                            stash_status: None,
                        },
                    });
                    Ok(())
                },
            ))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
