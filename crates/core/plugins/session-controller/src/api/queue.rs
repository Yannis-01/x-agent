//! HTTP 仅登记命令意图、查看本人队列或撤销尚未领取的任务。
use super::{
    ApiResult, Generation, MAX_PROMPT_BYTES, agent_error,
    compact::{compact_intent, valid_arguments},
    error_response, problem,
    prompt_async::check_workspace,
    read_json, runtime_unavailable, unauthenticated, valid_session_id,
};
use agent_plugin_http::{HttpRegistrar, Method};
use agent_runtime_control_contracts::{WorkCancelDecision, WorkCancelRequest};
use axum::{
    Json,
    body::Body,
    extract::{Extension, Path},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use context_management_contracts::session::SessionError;
use cordis_plugin_sdk::{PluginRunContext, ServiceRef};
use core_contracts::SessionId;
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::{
    ErrorResponse,
    requests::{prompt::SessionPreemptCancelBody, session::SessionSummarizeBody},
    responses::prompt::{PreemptCancelResponse, PreemptCancelResult, PreemptCancelResultReason},
};
use serde::Deserialize;
use serde_json::{Value, json};
use session_state_contracts::{
    EnqueueRequest, SessionStateService, StateError, WorkDisplay, WorkKind, WorkPayload,
    WorkSource, WorkStatus, WorkView,
};
use std::{io, sync::Arc};

const PATH: &str = "/api/v2/session/{session_id}/queue";
const ITEM: &str = "/api/v2/session/{session_id}/queue/{id}";
const PREEMPT_CANCEL: &str = "/api/v2/session/{session_id}/preempt_cancel";

/// 只接收业务参数，执行者与工作标识由服务端决定。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Command {
    /// 仅允许 command，Prompt 使用原提交入口。
    kind: String,
    /// 允许执行的命令名。
    name: String,
    /// 直接复用 summarize 业务契约。
    arguments: SessionSummarizeBody,
}

/// 本次操作的授权范围。
struct Queue {
    /// 受信调用者。
    principal: String,
    /// 已核实存在的目标会话。
    sid: SessionId,
    /// 当前工作区代次的协调服务。
    state: ServiceRef<SessionStateService>,
}

/// 只使用宿主写入的身份，保留设备所属用户边界。
pub(super) fn principal_key(principal: &RequestPrincipal) -> String {
    match principal {
        RequestPrincipal::Launcher => "launcher".into(),
        RequestPrincipal::Device { owner_id } => format!("device:{owner_id}"),
    }
}

/// 将协调错误转换为稳定的 HTTP 状态，避免暴露其他主体的参数。
pub(super) fn state_error(error: StateError) -> Box<ErrorResponse> {
    let (status, code, detail): (u16, _, _) = match error {
        StateError::NotFound => (404, "not_found", "queue item not found"),
        StateError::Forbidden => (403, "permission_denied", "access denied"),
        StateError::InvalidInput => (400, "validation", "invalid command"),
        StateError::Closing | StateError::Unavailable => return Box::new(runtime_unavailable()),
        _ => (
            409,
            "conflict",
            "queue operation conflicts with current work",
        ),
    };
    Box::new(problem(code, detail, false).with_status(status))
}

impl Queue {
    /// 以已绑定的工作区和会话服务确认操作范围，忽略客户指定的目录。
    async fn open(
        generation: &Generation,
        principal: Option<Extension<RequestPrincipal>>,
        session: String,
    ) -> ApiResult<Self> {
        let Extension(user) = principal.ok_or_else(|| Box::new(unauthenticated()))?;
        generation.controls()?;
        if !valid_session_id(&session) {
            return Err(Box::new(problem("validation", "invalid session id", false)));
        }
        let sid = SessionId::from(session);
        generation
            .sessions
            .api
            .get_session(&sid)
            .await
            .map_err(|error| match error {
                SessionError::NotFound => {
                    Box::new(problem("not_found", "session not found", false))
                }
                _ => Box::new(runtime_unavailable()),
            })?;
        check_workspace(generation, sid.as_str())?;
        if generation.cancellation.is_cancelled() {
            return Err(Box::new(runtime_unavailable()));
        }
        Ok(Self {
            principal: principal_key(&user),
            sid,
            state: generation
                .root
                .get()
                .map_err(|_| Box::new(runtime_unavailable()))?,
        })
    }

    /// 登记唯一的压缩命令；首项也必须经过 State 颁发执行资格。
    fn enqueue(self, command: Command) -> ApiResult<Response> {
        if command.kind != "command"
            || command.name != "compact"
            || !valid_arguments(&command.arguments)
        {
            return Err(state_error(StateError::InvalidInput));
        }
        let request = EnqueueRequest {
            session_id: self.sid,
            id: format!("command-{}", uuid::Uuid::new_v4()),
            principal: self.principal,
            owner: "compact".into(),
            kind: WorkKind::Command(command.name),
            source: WorkSource::Client,
            payload: WorkPayload::Command {
                intent: compact_intent(&command.arguments),
            },
            display: Some(WorkDisplay {
                text: "/compact".into(),
            }),
        };
        let receipt = self
            .state
            .call(|state, _| state.api.enqueue(request))
            .map_err(|_| Box::new(runtime_unavailable()))?
            .map_err(state_error)?;
        Ok((
            StatusCode::ACCEPTED,
            Json(json!({
                "commandUuid": receipt.id, "position": receipt.position,
            })),
        )
            .into_response())
    }

    /// 只返回当前主体可见的等待项与可领取命令，不透传内部调度信息。
    fn list(self) -> ApiResult<Response> {
        let view = self
            .state
            .call(|state, _| {
                session_state_contracts::with_queue_principal(&self.principal, || {
                    state.api.list(&self.sid)
                })
            })
            .map_err(|_| Box::new(runtime_unavailable()))?
            .map_err(state_error)?;
        let items = view.items.into_iter().map(public_item).collect::<Vec<_>>();
        Ok((
            [("cache-control", "no-store")],
            Json(json!({
                "items": items, "readyCommand": view.ready_command, "revision": view.revision,
            })),
        )
            .into_response())
    }

    /// 撤销排队输入后同步结算 Runtime 等待者。命令没有提交报告。
    fn remove(
        self,
        generation: &Generation,
        id: &session_state_contracts::WorkId,
    ) -> ApiResult<Response> {
        let runtime = generation.controls()?;
        let removed = self
            .state
            .call(|state, _| {
                session_state_contracts::with_queue_principal(&self.principal, || {
                    state.api.remove(&self.sid, id)
                })
            })
            .map_err(|_| Box::new(runtime_unavailable()))?
            .map_err(state_error)?;
        if removed.kind == WorkKind::Prompt {
            runtime
                .call(|runtime, _| runtime.api.settle_removed_prompt(&self.sid, &removed.id))
                .map_err(|_| Box::new(runtime_unavailable()))?
                .map_err(agent_error)?;
        }
        Ok(Json(true).into_response())
    }

    /// 按输入顺序逐条撤销客户任务，Pending 成功删除，已领取任务报告为 consumed。
    fn preempt_cancel(
        self,
        generation: &Generation,
        command_uuids: Vec<String>,
    ) -> ApiResult<Response> {
        let runtime = generation.controls()?;
        let mut results = Vec::with_capacity(command_uuids.len());
        for command_uuid in command_uuids {
            let outcome = self
                .state
                .call(|state, _| {
                    session_state_contracts::with_queue_principal(&self.principal, || {
                        state.api.remove(&self.sid, &command_uuid)
                    })
                })
                .map_err(|_| Box::new(runtime_unavailable()))?;
            match outcome {
                Ok(removed) => {
                    if removed.kind == WorkKind::Prompt {
                        runtime
                            .call(|runtime, _| {
                                runtime.api.settle_removed_prompt(&self.sid, &removed.id)
                            })
                            .map_err(|_| Box::new(runtime_unavailable()))?
                            .map_err(agent_error)?;
                    }
                    results.push(PreemptCancelResult {
                        command_uuid,
                        removed: true,
                        reason: None,
                    });
                }
                Err(StateError::NotFound) | Err(StateError::Forbidden) => {
                    results.push(PreemptCancelResult {
                        command_uuid,
                        removed: false,
                        reason: Some(PreemptCancelResultReason::NotFound),
                    });
                }
                Err(StateError::NotReady) => {
                    let decision = runtime
                        .call(|runtime, _| {
                            runtime.api.cancel_work(WorkCancelRequest {
                                session_id: self.sid.clone(),
                                work_id: command_uuid.clone(),
                                principal: self.principal.clone(),
                            })
                        })
                        .map_err(|_| Box::new(runtime_unavailable()))?
                        .map_err(agent_error)?;
                    results.push(match decision {
                        WorkCancelDecision::Removed => PreemptCancelResult {
                            command_uuid,
                            removed: true,
                            reason: None,
                        },
                        WorkCancelDecision::Consumed | WorkCancelDecision::NotFound => {
                            PreemptCancelResult {
                                command_uuid,
                                removed: false,
                                reason: Some(if decision == WorkCancelDecision::Consumed {
                                    PreemptCancelResultReason::Consumed
                                } else {
                                    PreemptCancelResultReason::NotFound
                                }),
                            }
                        }
                    });
                }
                Err(error) => return Err(state_error(error)),
            }
        }
        Ok(Json(PreemptCancelResponse { results }).into_response())
    }
}

/// 显式投影公开字段，不能从展示文本推断命令类型。
fn public_item(item: WorkView) -> Value {
    let (kind, name) = match item.kind {
        WorkKind::Prompt => ("prompt", None),
        WorkKind::Command(name) => ("command", Some(name)),
    };
    let status = match item.status {
        WorkStatus::Pending => "pending",
        WorkStatus::Running => "running",
    };
    json!({
        "commandUuid": item.id, "kind": kind, "name": name, "status": status,
        "text": item.display.map(|display| display.text), "queuedAtMs": item.queued_at_ms,
    })
}

/// 三条路由共用本代次的鉴权与错误处理。
pub(crate) fn register(
    ctx: &PluginRunContext,
    http: &HttpRegistrar,
    generation: Arc<Generation>,
) -> io::Result<()> {
    http.register(ctx, Method::POST, PATH, {
        let generation = generation.clone();
        move |user: Option<Extension<RequestPrincipal>>, Path(sid): Path<String>, body: Body| {
            let generation = generation.clone();
            async move {
                let generation = generation
                    .active()
                    .ok_or_else(|| error_response(Box::new(runtime_unavailable())))?;
                let command = read_json(body, MAX_PROMPT_BYTES)
                    .await
                    .map_err(error_response)?;
                Queue::open(&generation, user, sid)
                    .await
                    .and_then(|q| q.enqueue(command))
                    .map_err(error_response)
            }
        }
    })?;
    http.register(ctx, Method::GET, PATH, {
        let generation = generation.clone();
        move |user: Option<Extension<RequestPrincipal>>, Path(sid): Path<String>| {
            let generation = generation.clone();
            async move {
                let generation = generation
                    .active()
                    .ok_or_else(|| error_response(Box::new(runtime_unavailable())))?;
                Queue::open(&generation, user, sid)
                    .await
                    .and_then(Queue::list)
                    .map_err(error_response)
            }
        }
    })?;
    let delete_generation = generation.clone();
    http.register(ctx, Method::DELETE, ITEM, {
        move |user: Option<Extension<RequestPrincipal>>, Path((sid, id)): Path<(String, String)>| {
            let generation = delete_generation.clone();
            async move {
                let generation = generation
                    .active()
                    .ok_or_else(|| error_response(Box::new(runtime_unavailable())))?;
                Queue::open(&generation, user, sid)
                    .await
                    .and_then(|q| q.remove(&generation, &id))
                    .map_err(error_response)
            }
        }
    })?;
    let preempt_generation = generation.clone();
    http.register(ctx, Method::POST, PREEMPT_CANCEL, {
        move |user: Option<Extension<RequestPrincipal>>, Path(sid): Path<String>, body: Body| {
            let generation = preempt_generation.clone();
            async move {
                let generation = generation
                    .active()
                    .ok_or_else(|| error_response(Box::new(runtime_unavailable())))?;
                let request: SessionPreemptCancelBody = read_json(body, MAX_PROMPT_BYTES)
                    .await
                    .map_err(error_response)?;
                Queue::open(&generation, user, sid)
                    .await
                    .and_then(|queue| queue.preempt_cancel(&generation, request.command_uuids))
                    .map_err(error_response)
            }
        }
    })?;
    Ok(())
}
