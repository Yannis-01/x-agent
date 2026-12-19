//! compact 自己的 HTTP 入口：`POST /api/v1|v2/session/{session_id}/summarize`。

mod tasks;

use axum::extract::Extension;
use context_management_contracts::session::MessageExt;
use cordis_plugin_sdk::{Context, ServiceRef};
use core_runtime_services::{
    event_scopes::EventScopesService, http_server::RequestPrincipal,
    recovery::WorkspaceReviewService,
};
use session_state_contracts::{
    QueueRecoveryService, SessionStateService, compact::valid_arguments,
};
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_plugin_http::{Json, Method, Path};
use axum::response::IntoResponse;
use context_management_contracts::CancellationToken;
use context_management_contracts::session::MessageId;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session_management::compact::{
    CompactDirection, CompactRequest, CompactTrigger, CompactionFailure,
};
use context_management_contracts::session_management::service::compact::CompactService;
use core_contracts::{ModelRef, SessionId};
use core_wire::ErrorResponse;
use core_wire::requests::session::{SessionSummarizeBody, SessionSummarizeRequestDirection};
use core_wire::responses::session::{
    SessionSummarizeResponse, SessionSummarizeResponseDirection, SessionSummarizeResponseResult,
    SessionSummarizeResponseTrigger,
};

const SUMMARIZE_V1_PATH: &str = "/api/v1/session/{session_id}/summarize";
const SUMMARIZE_V2_PATH: &str = "/api/v2/session/{session_id}/summarize";
const SUMMARY_TIMEOUT: Duration = Duration::from_secs(300);
const LOG_TARGET: &str = "codeagent_compact_http";

type Reply = Result<Option<SessionSummarizeResponse>, Box<ErrorResponse>>;

/// 两条 HTTP 路由共同持有的本代次服务；单次执行令牌只在任务内创建。
struct CompactHttp {
    /// 当前工作区根上下文，读取授权绑定。
    root: Context,
    /// 本代的业务执行入口。
    compact: Arc<CompactService>,
    /// 校验会话并读取已提交的摘要。
    sessions: ServiceRef<SessionService>,
    /// 会话互斥与取消服务。
    state: ServiceRef<SessionStateService>,
    /// 启用恢复的宿主提供的持久化日志。
    recovery: Option<Arc<QueueRecoveryService>>,
    /// 插件退役时统一停止并排空的命令。
    tasks: tasks::Tasks,
}

/// 两个版本只在成功响应时机与返回值上不同，共用命令领取和安全释放。
pub(super) fn register(
    ctx: &cordis_plugin_sdk::PluginRunContext,
    http: &agent_plugin_http::HttpRegistrar,
    compact: Arc<CompactService>,
    sessions: ServiceRef<SessionService>,
) -> io::Result<()> {
    let service = Arc::new(CompactHttp {
        root: ctx.context().clone(),
        compact,
        sessions,
        state: ctx.get().map_err(io::Error::other)?,
        recovery: ctx.service_snapshot().ok(),
        tasks: tasks::Tasks::new(),
    });
    let retired = service.clone();
    ctx.defer("compact-http", move || async move {
        retired.tasks.shutdown().await
    })
    .map_err(io::Error::other)?;
    for (path, v1) in [(SUMMARIZE_V1_PATH, true), (SUMMARIZE_V2_PATH, false)] {
        let service = service.clone();
        http.register(
            ctx,
            Method::POST,
            path,
            move |principal: Option<Extension<RequestPrincipal>>,
                  Path(session): Path<String>,
                  Json(body): Json<SessionSummarizeBody>| {
                let service = service.clone();
                async move {
                    match service.handle(principal, session, body, v1).await {
                        Ok(Some(response)) => Json(response).into_response(),
                        Ok(None) => Json(true).into_response(),
                        Err(error) => error_response(error),
                    }
                }
            },
        )?;
    }
    Ok(())
}

impl CompactHttp {
    /// 先验证权限、会话和参数，拒绝时不动队列。
    async fn handle(
        self: Arc<Self>,
        user: Option<Extension<RequestPrincipal>>,
        session: String,
        body: SessionSummarizeBody,
        v1: bool,
    ) -> Reply {
        let Extension(user) =
            user.ok_or_else(|| failure(401, "permission_denied", "Bearer token required"))?;
        if session.is_empty() || session.trim() != session || !valid_arguments(&body) {
            return Err(failure(400, "validation", "invalid compact arguments"));
        }
        let sid = SessionId::from(session);
        let lookup = sid.clone();
        let exists = self
            .sessions
            .call_async(move |service, _| async move { service.api.session_exists(&lookup).await })
            .await
            .map_err(|_| unavailable())?
            .map_err(|_| failure(500, "internal", "session read failed"))?;
        if !exists {
            return Err(failure(404, "not_found", "session not found"));
        }
        self.check_workspace(&sid)?;
        self.dispatch(sid, user, body, v1).await
    }

    /// 入队后工作区可能被隔离，执行时必须复核宿主绑定。
    fn check_workspace(&self, sid: &SessionId) -> Result<(), Box<ErrorResponse>> {
        use cordis_plugin_sdk::ServiceLookupError;
        let review = match self.root.get::<WorkspaceReviewService>() {
            Ok(service) => service,
            Err(ServiceLookupError::Missing { .. } | ServiceLookupError::Undeclared { .. }) => {
                return Ok(());
            }
            Err(_) => return Err(unavailable()),
        };
        let binding = self
            .root
            .get::<EventScopesService>()
            .map_err(|_| unavailable())?
            .call(|scopes, _| scopes.0.session(sid.as_str()))
            .map_err(|_| unavailable())?;
        if let Some(workspace) = binding
            .as_ref()
            .and_then(|b| b.origin().workspace.as_deref())
            && review
                .call(|service, _| service.0.quarantined(workspace))
                .map_err(|_| unavailable())?
                .map_err(|_| unavailable())?
        {
            return Err(failure(
                409,
                "workspace_quarantined",
                "workspace requires review",
            ));
        }
        Ok(())
    }

    /// 等待所有写入完成，v2 还要按实际落库操作编号读取摘要。
    async fn summarize(&self, session_id: &SessionId, request: CompactRequest, v1: bool) -> Reply {
        let trigger = request.trigger;
        let direction = request.direction;
        let committed = self
            .compact
            .api
            .request_compaction(session_id, request)
            .await
            .map_err(compaction_failure)?;
        if v1 {
            return Ok(None);
        }
        let summary_id = format!("compact-summary-{}", committed.operation_id);
        let sid = session_id.clone();
        let view = self
            .sessions
            .call(move |service, _| service.api.get_session_messages(&sid, None))
            .map_err(|error| {
                Box::new(problem(
                    "internal",
                    &format!("session read failed: {error}"),
                    false,
                ))
            })?
            .map_err(|error| {
                Box::new(problem(
                    "internal",
                    &format!("session read failed: {error:?}"),
                    false,
                ))
            })?;
        let summary = view
            .messages
            .into_iter()
            .find(|message| message.head().id.0 == summary_id)
            .and_then(|message| {
                message.conversation().and_then(|body| {
                    body.content.iter().find_map(|block| match block {
                        context_management_contracts::session::MessageBlock::Text { text } => {
                            Some(text.clone())
                        }
                        _ => None,
                    })
                })
            })
            .map(|text| {
                text.strip_prefix("Compact summary\n")
                    .unwrap_or(text.as_str())
                    .to_owned()
            })
            .ok_or_else(|| {
                Box::new(problem(
                    "internal",
                    "compaction summary was not persisted",
                    false,
                ))
            })?;
        Ok(Some(SessionSummarizeResponse {
            result: SessionSummarizeResponseResult::Ok,
            reason: None,
            summary_text: Some(Some(summary)),
            pre_tokens: None,
            post_tokens: None,
            auto_compact_threshold: None,
            trigger: Some(Some(response_trigger(trigger))),
            messages_summarized: None,
            user_context: None,
            direction: direction.map(|value| Some(response_direction(value))),
            compression_count: None,
        }))
    }
}

/// 由请求体构造压缩请求；v1/v2 共用同一份参数解释。
fn summarize_request(body: SessionSummarizeBody) -> CompactRequest {
    let trigger = if body.auto == Some(true) {
        CompactTrigger::Auto
    } else {
        CompactTrigger::Manual
    };
    let direction = body.direction.map(direction_from_request);
    CompactRequest {
        operation_id: uuid::Uuid::new_v4().to_string(),
        trigger,
        custom_instructions: body.custom_instructions,
        message_id: body.message_id.map(MessageId),
        direction,
        model: ModelRef {
            provider_id: Some(body.provider_id),
            model_id: body.model_id,
        },
        deadline: Instant::now() + SUMMARY_TIMEOUT,
        cancellation: CancellationToken::new(),
    }
}

/// 将协议方向转换为压缩服务方向。
fn direction_from_request(value: SessionSummarizeRequestDirection) -> CompactDirection {
    match value {
        SessionSummarizeRequestDirection::UpTo => CompactDirection::UpTo,
        SessionSummarizeRequestDirection::From => CompactDirection::From,
    }
}

/// 对外保留原有手动和自动两种触发方式。
fn response_trigger(value: CompactTrigger) -> SessionSummarizeResponseTrigger {
    match value {
        CompactTrigger::Auto => SessionSummarizeResponseTrigger::Auto,
        CompactTrigger::Manual | CompactTrigger::Reactive => {
            SessionSummarizeResponseTrigger::Manual
        }
    }
}

/// 将服务方向转回响应字段。
fn response_direction(value: CompactDirection) -> SessionSummarizeResponseDirection {
    match value {
        CompactDirection::UpTo => SessionSummarizeResponseDirection::UpTo,
        CompactDirection::From => SessionSummarizeResponseDirection::From,
    }
}

/// 返回可由 HTTP 边界直接投影的固定错误。
fn failure(status: u16, code: &str, detail: &str) -> Box<ErrorResponse> {
    Box::new(problem(code, detail, false).with_status(status))
}

/// 无法确认服务代次或结算结果时拒绝继续执行。
fn unavailable() -> Box<ErrorResponse> {
    failure(503, "unavailable", "compact service unavailable")
}

/// 生成原有的错误信封。
fn problem(code: &str, detail: &str, retryable: bool) -> ErrorResponse {
    ErrorResponse::new(code, detail, retryable)
}

/// 将错误信封携带的状态码写入 HTTP 响应。
fn error_response(error: Box<ErrorResponse>) -> axum::response::Response {
    let status = axum::http::StatusCode::from_u16(error.status)
        .expect("ErrorResponse carries a valid HTTP status");
    (status, Json(error)).into_response()
}

/// 将已安全结束的业务失败映射为原压缩错误码。
fn compaction_failure(failure: CompactionFailure) -> Box<ErrorResponse> {
    match failure {
        CompactionFailure::Aborted { .. } => {
            Box::new(problem("conflict", "compaction was cancelled", false).with_status(409u16))
        }
        // 分类走类型化标识，不再对 `Debug` 全文做子串匹配。
        CompactionFailure::Failed {
            kind: "session_not_found",
            ..
        } => Box::new(problem("not_found", "session not found", false).with_status(404u16)),
        CompactionFailure::Failed {
            kind: "not_enough_messages" | "validation_failed",
            error,
            ..
        } => Box::new(problem("validation", &error, false).with_status(400u16)),
        CompactionFailure::Failed {
            kind: "revision_conflict",
            ..
        } => Box::new(
            problem("conflict", "session changed while compacting", true).with_status(409u16),
        ),
        CompactionFailure::Failed { error, .. } => Box::new(
            problem("internal", &format!("compaction failed: {error}"), false).with_status(500u16),
        ),
    }
}
