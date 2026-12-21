//! HTTP 仅登记命令意图、查看本人队列或撤销尚未领取的任务。
use super::{
    ApiResult, Generation, MAX_PROMPT_BYTES,
    compact::{compact_intent, valid_arguments},
    error_response, problem,
    prompt_async::check_workspace,
    read_json, runtime_unavailable, unauthenticated, valid_session_id,
};
use agent_plugin_http::{HttpRegistrar, Json, Method, Path};
use axum::{
    body::Body,
    extract::Extension,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use context_management_contracts::session::SessionError;
use cordis_plugin_sdk::{PluginRunContext, ServiceRef};
use core_contracts::SessionId;
use core_openapi::v2::session::{
    QueueCommand, QueueItem, QueueItemPath, QueueReceipt, QueueRequest, QueueResponse,
};
use core_runtime_services::http_server::RequestPrincipal;
use core_wire::requests::prompt::SessionPreemptCancelPath;
use core_wire::requests::session::SessionSummarizePath;
use core_wire::{
    ErrorResponse,
    requests::{prompt::SessionPreemptCancelBody, session::SessionSummarizeBody},
    responses::prompt::{PreemptCancelResponse, PreemptCancelResult, PreemptCancelResultReason},
};
use serde::Deserialize;
use session_state_contracts::{
    EnqueueRequest, SessionStateService, StateError, WorkCancelDecision, WorkDisplay, WorkKind,
    WorkPayload, WorkSource, WorkStatus, WorkView,
};
use std::{io, sync::Arc};

const PATH: &str = "/api/v2/session/{sessionID}/queue";
const ITEM: &str = "/api/v2/session/{sessionID}/queue/{id}";
const PREEMPT_CANCEL: &str = "/api/v2/session/{sessionID}/preempt_cancel";

/// 不支持的命令和格式错误的请求使用不同的错误消息。仅在 SDK 解码失败时
/// 检查旧格式，保留鉴权后才报告 invalid command 的行为。
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum QueueInput {
    Request(QueueRequest),
    Unsupported {
        #[serde(rename = "kind")]
        _kind: String,
        #[serde(rename = "name")]
        _name: String,
        #[serde(rename = "arguments")]
        _arguments: SessionSummarizeBody,
    },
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
    fn enqueue(self, command: QueueRequest) -> ApiResult<Response> {
        let QueueRequest::Command {
            name: QueueCommand::Compact,
            arguments,
        } = command;
        if !valid_arguments(&arguments) {
            return Err(state_error(StateError::InvalidInput));
        }
        let request = EnqueueRequest {
            session_id: self.sid,
            id: format!("command-{}", uuid::Uuid::new_v4()),
            principal: self.principal,
            owner: "compact".into(),
            kind: WorkKind::Command("compact".into()),
            source: WorkSource::Client,
            payload: WorkPayload::Command {
                intent: compact_intent(&arguments),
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
            Json(QueueReceipt {
                command_uuid: receipt.id,
                position: receipt.position,
            }),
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
            Json(QueueResponse {
                items,
                ready_command: view.ready_command,
                revision: view.revision,
            }),
        )
            .into_response())
    }

    /// 删除 Pending 输入；Prompt 由 Session State 经 Waterfall 结算 Runtime 等待者。
    async fn remove(self, id: &session_state_contracts::WorkId) -> ApiResult<Response> {
        let principal = self.principal.clone();
        let removed = self
            .state
            .call(|state, _| {
                session_state_contracts::with_queue_principal(&principal, || {
                    state.api.remove(&self.sid, id)
                })
            })
            .map_err(|_| Box::new(runtime_unavailable()))?
            .map_err(state_error)?;
        if removed.kind == WorkKind::Prompt {
            let sid = self.sid.clone();
            let work_id = removed.id.clone();
            self.state
                .call_async(|state, _| async move {
                    state
                        .api
                        .settle_removed_prompt(&sid, &work_id, &principal)
                        .await
                })
                .await
                .map_err(|_| Box::new(runtime_unavailable()))?
                .map_err(state_error)?;
        }
        Ok(Json(true).into_response())
    }

    /// 按输入顺序逐条撤销客户任务，Pending 成功删除，已领取任务报告为 consumed。
    async fn preempt_cancel(self, command_uuids: Vec<String>) -> ApiResult<Response> {
        let mut results = Vec::with_capacity(command_uuids.len());
        for command_uuid in command_uuids {
            let sid = self.sid.clone();
            let principal = self.principal.clone();
            let work_id = command_uuid.clone();
            let outcome = self
                .state
                .call_async(|state, _| async move {
                    state.api.preempt_cancel(&sid, &work_id, &principal).await
                })
                .await
                .map_err(|_| Box::new(runtime_unavailable()))?;
            match outcome {
                Ok(WorkCancelDecision::Removed) => {
                    results.push(PreemptCancelResult {
                        command_uuid,
                        removed: true,
                        reason: None,
                    });
                }
                Ok(WorkCancelDecision::Consumed) => {
                    results.push(PreemptCancelResult {
                        command_uuid,
                        removed: false,
                        reason: Some(PreemptCancelResultReason::Consumed),
                    });
                }
                Ok(WorkCancelDecision::NotFound | WorkCancelDecision::Settled) => {
                    results.push(PreemptCancelResult {
                        command_uuid,
                        removed: false,
                        reason: Some(PreemptCancelResultReason::NotFound),
                    });
                }
                Err(error) => return Err(state_error(error)),
            }
        }
        Ok(Json(PreemptCancelResponse { results }).into_response())
    }
}

/// 显式投影公开字段，不能从展示文本推断命令类型。
fn public_item(item: WorkView) -> QueueItem {
    let (kind, name) = match item.kind {
        WorkKind::Prompt => ("prompt", None),
        WorkKind::Command(name) => ("command", Some(name)),
    };
    let status = match item.status {
        WorkStatus::Pending => "pending",
        WorkStatus::Running => "running",
    };
    QueueItem {
        command_uuid: item.id,
        kind: kind.into(),
        name,
        status: status.into(),
        text: item.display.map(|display| display.text),
        queued_at_ms: item.queued_at_ms,
    }
}

/// 三条路由共用本代次的鉴权与错误处理。
pub(crate) fn register(
    ctx: &PluginRunContext,
    http: &HttpRegistrar,
    generation: Arc<Generation>,
) -> io::Result<()> {
    http.register(ctx, Method::POST, PATH, {
        let generation = generation.clone();
        move |user: Option<Extension<RequestPrincipal>>,
              Path(SessionSummarizePath { session_id: sid }): Path<SessionSummarizePath>,
              body: Body| {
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
                    .and_then(|q| match command {
                        QueueInput::Request(request) => q.enqueue(request),
                        QueueInput::Unsupported { .. } => {
                            Err(state_error(StateError::InvalidInput))
                        }
                    })
                    .map_err(error_response)
            }
        }
    })?;
    http.register(ctx, Method::GET, PATH, {
        let generation = generation.clone();
        move |user: Option<Extension<RequestPrincipal>>,
              Path(SessionSummarizePath { session_id: sid }): Path<SessionSummarizePath>| {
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
        move |user: Option<Extension<RequestPrincipal>>,
              Path(QueueItemPath {
                  session_id: sid,
                  id,
              }): Path<QueueItemPath>| {
            let generation = delete_generation.clone();
            async move {
                let generation = generation
                    .active()
                    .ok_or_else(|| error_response(Box::new(runtime_unavailable())))?;
                match Queue::open(&generation, user, sid).await {
                    Ok(queue) => queue.remove(&id).await.map_err(error_response),
                    Err(error) => Err(error_response(error)),
                }
            }
        }
    })?;
    let preempt_generation = generation.clone();
    http.register(ctx, Method::POST, PREEMPT_CANCEL, {
        move |user: Option<Extension<RequestPrincipal>>,
              Path(SessionPreemptCancelPath { session_id: sid }): Path<SessionPreemptCancelPath>,
              body: Body| {
            let generation = preempt_generation.clone();
            async move {
                let generation = generation
                    .active()
                    .ok_or_else(|| error_response(Box::new(runtime_unavailable())))?;
                let request: SessionPreemptCancelBody = read_json(body, MAX_PROMPT_BYTES)
                    .await
                    .map_err(error_response)?;
                match Queue::open(&generation, user, sid).await {
                    Ok(queue) => queue
                        .preempt_cancel(request.command_uuids)
                        .await
                        .map_err(error_response),
                    Err(error) => Err(error_response(error)),
                }
            }
        }
    })?;
    Ok(())
}
