//! goal 的 HTTP 接口：`POST /api/v2/session/{sessionID}/goal`（设计 9.3 节）。
//!
//! 接口只有这一个，请求体里的 `action` 决定要做什么：查看、创建或替换目标、设置预算、暂停、
//! 恢复、清除。它与 `/goal` 命令做的是同一组操作，都调用 goal 的业务接口，所以两条入口的行为
//! 一致。
//!
//! - [`handle`] 处理一次请求，返回操作之后的目标。
//! - [`api_error`] 把业务接口的错误映射成 HTTP 错误。
//! - [`register`] 在 HTTP 服务上登记这条路由。
//!
//! 对外的目标对象里没有版本号（设计 9.4.1 节）：Core 当前依赖的对外数据类型
//! `ThreadGoalValue` 没有这个字段。

use std::io;
use std::sync::Arc;

use agent_plugin_http::{ApiError, ApiErrorCode, HttpRegistrar, Json, Method, Path, StatusCode};
use axum::{extract::Request, response::IntoResponse};
use context_management_contracts::SessionId;
use context_management_contracts::session::SessionError;
use context_management_contracts::session::service::SessionService;
use cordis_plugin_sdk::PluginRunContext;
use core_wire::requests::session::{
    GoalActionRequest, GoalActionRequestAction, SessionGoalActionPath,
};
use core_wire::responses::session::ThreadGoal;

use crate::goal::format::replacement_prompt;
use crate::goal::service::{
    GoalError, GoalService, KIND_FIRST_TURN, SetOutcome, SubmitError, starts_run,
};
use crate::goal::state::{GoalStatus, Rejection};
use crate::goal::store::StoreError;
use crate::goal::wire;

/// 目标接口的路径。`{sessionID}` 是路径参数，处理器用 `SessionGoalActionPath` 取值。
pub const GOAL_PATH: &str = "/api/v2/session/{sessionID}/goal";

/// 登记目标接口的路由。
///
/// 路由属于 `ctx` 所在的插件代次：代次退出时路由随之撤销。
pub fn register(
    ctx: &PluginRunContext,
    http: &HttpRegistrar,
    service: Arc<GoalService>,
    sessions: Arc<SessionService>,
) -> io::Result<()> {
    http.register(
        ctx,
        Method::POST,
        GOAL_PATH,
        move |Path(SessionGoalActionPath { session_id }): Path<SessionGoalActionPath>,
              request: Request| {
            let service = Arc::clone(&service);
            let sessions = Arc::clone(&sessions);
            async move {
                let Json(body) = Json::<GoalActionRequest>::from_request_with_error_code(
                    request,
                    &(),
                    "session.goal.invalid_request",
                )
                .await?;
                let session_id = SessionId::from(session_id);
                ensure_session_open(&sessions, &session_id)
                    .await
                    .map_err(IntoResponse::into_response)?;
                handle(&service, &session_id, body)
                    .await
                    .map(Json)
                    .map_err(IntoResponse::into_response)
            }
        },
    )
}

/// 检查会话存在并恢复未登记的冷会话。
///
/// 会话资源不存在时使用统一的 `session.not_found` 错误。会话服务的其它失败属于服务端故障，
/// 不能误报成资源不存在。
async fn ensure_session_open(
    sessions: &SessionService,
    session_id: &SessionId,
) -> Result<(), ApiError> {
    let exists = sessions
        .api
        .session_exists(session_id)
        .await
        .map_err(session_error)?;
    if !exists {
        return Err(ApiError::not_found(
            "session.not_found",
            "session not found",
        ));
    }
    sessions
        .api
        .open_session(session_id, None, None)
        .await
        .map_err(session_error)?;
    Ok(())
}

/// 把会话服务错误映射为资源不存在或服务端故障。
fn session_error(error: SessionError) -> ApiError {
    if matches!(error, SessionError::NotFound) {
        ApiError::not_found("session.not_found", "session not found")
    } else {
        ApiError::internal("session read failed").with_error_code("session.server_error")
    }
}

/// 处理一次请求，返回操作之后的目标。
///
/// `show` 和 `clear` 在没有目标时返回 `None`，序列化成 `null`。需要确认替换时返回 409，错误码
/// 是 `session.goal.pending_replacement`，错误信息里带有确认所需的内容。
///
/// 与命令入口相同，这里不检查会话是否正在运行（设计 Q-19）。需要启动运行的操作在目标写入成功
/// 之后向 Runtime 提交输入；提交失败时目标已经保存，请求以错误结束，错误信息说明运行为什么
/// 没有启动。
pub async fn handle(
    service: &GoalService,
    session_id: &SessionId,
    body: GoalActionRequest,
) -> Result<ThreadGoal, ApiError> {
    match body.action {
        GoalActionRequestAction::Show => current_goal(service, session_id).await,
        GoalActionRequestAction::Set => {
            let confirmed = body.confirmed.unwrap_or(false);
            set(
                service,
                session_id,
                body.objective.as_deref(),
                body.token_budget,
                confirmed,
            )
            .await
        }
        GoalActionRequestAction::Budget => {
            let Some(token_budget) = body.token_budget else {
                return Err(invalid_request(
                    "the budget action needs a tokenBudget; pass null to clear the budget",
                ));
            };
            let token_budget = token_budget.map(budget_from_wire).transpose()?;
            // 预算触顶的目标会因为这次修改回到进行中：修改之前先记下它是不是。
            let was_limited = matches!(
                service.get(session_id).await,
                Ok(Some(goal)) if goal.status == GoalStatus::BudgetLimited
            );
            let goal = service
                .set_budget(session_id, token_budget)
                .await
                .map_err(|error| api_error(&error))?;
            if was_limited
                && goal
                    .as_ref()
                    .is_some_and(|goal| goal.status == GoalStatus::Active)
            {
                start_run(service, session_id).await?;
            }
            Ok(goal.as_ref().map(wire::to_wire))
        }
        GoalActionRequestAction::Pause => service
            .pause(session_id)
            .await
            .map(|goal| Some(wire::to_wire(&goal)))
            .map_err(|error| api_error(&error)),
        GoalActionRequestAction::Resume => {
            service
                .resume(session_id)
                .await
                .map_err(|error| api_error(&error))?;
            start_run(service, session_id).await?;
            current_goal(service, session_id).await
        }
        GoalActionRequestAction::Clear => {
            service
                .clear(session_id)
                .await
                .map_err(|error| api_error(&error))?;
            Ok(None)
        }
    }
}

/// 提交目标：创建、更新、请求确认替换，或者按确认执行替换。
///
/// `token_budget` 是请求里的 `tokenBudget` 字段：外层为 `None` 表示请求里没有这个字段，内层为
/// `None` 表示传了 `null`。
async fn set(
    service: &GoalService,
    session_id: &SessionId,
    objective: Option<&str>,
    token_budget: Option<Option<i64>>,
    confirmed: bool,
) -> Result<ThreadGoal, ApiError> {
    let Some(objective) = objective else {
        return Err(invalid_request("the set action needs an objective"));
    };
    let current = service
        .get(session_id)
        .await
        .map_err(|error| api_error(&error))?;
    // 重新提交文本相同的目标之前，先记下它是否在进行中：暂停（或预算触顶）的目标会因为这次
    // 提交回到进行中，那等于一次恢复，需要启动运行。进行中的目标改预算不需要。
    let was_active = current
        .as_ref()
        .is_some_and(|goal| goal.status == GoalStatus::Active);
    // 重新提交文本相同的目标是对现有目标的更新。按 3.2 的覆盖语义，请求里没有
    // `tokenBudget` 字段也会清除现有预算。其余情况（没有目标、已有的目标已经完成、请求替换、
    // 确认替换）里目标是一个新的目标，没有这个字段同样表示不带预算。
    //
    // 请求替换和确认替换必须按字面的内容：业务接口要求确认的内容与待替换记录一致，而记录里的
    // 预算是用户请求替换时给出的。
    //
    // 字段为 `null` 在任何情况下都表示清除预算。
    let token_budget = match token_budget {
        None => None,
        Some(budget) => budget.map(budget_from_wire).transpose()?,
    };
    let outcome = service
        .set(session_id, objective, token_budget, confirmed)
        .await
        .map_err(|error| api_error(&error))?;
    // 要不要启动运行由 `starts_run` 判断，与 `/goal` 命令相同。
    if let SetOutcome::NeedsConfirmation { current, pending } = outcome {
        return Err(replacement_error(
            &current.objective,
            &pending.objective,
            pending.token_budget,
        ));
    }
    // 目标一直在进行中，或者新预算仍然触顶时 `starts_run` 为假：只改了预算，不启动运行。
    if starts_run(&outcome, was_active) {
        start_run(service, session_id).await?;
    }
    current_goal(service, session_id).await
}

/// 读出会话的当前目标，作为请求的响应。
async fn current_goal(
    service: &GoalService,
    session_id: &SessionId,
) -> Result<ThreadGoal, ApiError> {
    service
        .get(session_id)
        .await
        .map(|goal| goal.as_ref().map(wire::to_wire))
        .map_err(|error| api_error(&error))
}

/// 目标写入成功之后，启动它的第一次运行。
///
/// 提交失败时目标已经保存：请求以错误结束，错误信息说明运行为什么没有启动。
async fn start_run(service: &GoalService, session_id: &SessionId) -> Result<(), ApiError> {
    service
        .submit(session_id, KIND_FIRST_TURN)
        .await
        .map_err(|error| api_error(&error))
}

/// 把请求里的预算换算成内部的写法。
///
/// 预算必须是一个正整数：0、负数和超出 `u64` 范围的值都不接受。
fn budget_from_wire(tokens: i64) -> Result<u64, ApiError> {
    u64::try_from(tokens)
        .ok()
        .filter(|tokens| *tokens > 0)
        .ok_or_else(|| invalid_request("the token budget must be a positive integer"))
}

/// 需要先确认替换时返回的错误（设计 9.3.1 节）。
///
/// 信息里带有确认所需的全部内容：当前的目标、新的目标和确认的方式。确认的方式有两种，先是
/// 终端里的命令（设计 9.2.1 节的提示），再是 HTTP 的做法：HTTP 的客户端未必有终端。
fn replacement_error(current: &str, new: &str, token_budget: Option<u64>) -> ApiError {
    let message = format!(
        "{}\nTo confirm over HTTP, send the same set request again with confirmed set to true.",
        replacement_prompt(current, new, token_budget)
    );
    goal_error(
        StatusCode::CONFLICT,
        ApiErrorCode::PendingGoalReplacement,
        message,
    )
}

/// 请求的参数不正确。
fn invalid_request(message: &str) -> ApiError {
    goal_error(
        StatusCode::BAD_REQUEST,
        ApiErrorCode::InvalidRequest,
        message,
    )
}

/// 目标接口上的错误：状态码、类别和信息。
///
/// 错误原因使用 goal 接口的稳定命名空间，并保留 3.2 基线中的两个历史别名。
fn goal_error(status: StatusCode, code: ApiErrorCode, message: impl Into<String>) -> ApiError {
    ApiError::new(status, code, message)
        .expect("the goal error categories allow their statuses")
        .with_error_code(goal_error_code(code))
}

/// 返回 goal 接口对外暴露的稳定错误码。
///
/// `NoCurrentGoal` 和 `PendingGoalReplacement` 的内部类别名与 3.2 基线不同，分别保留为
/// `not_found` 和 `pending_replacement`。其他类别沿用公共错误类别名，并统一加上 `session.goal`
/// 命名空间。
fn goal_error_code(code: ApiErrorCode) -> String {
    let suffix = match code {
        ApiErrorCode::NoCurrentGoal => "not_found",
        ApiErrorCode::PendingGoalReplacement => "pending_replacement",
        code => code.as_str(),
    };
    format!("session.goal.{suffix}")
}

/// 业务接口的错误在 HTTP 上的说法（设计 9.3.3 节）。
///
/// 每一种错误都有明确的映射。目标已保存、只是运行没有启动的四种情况（[`SubmitError`]）返回
/// 各自的状态码和说明，不归入“没有当前目标”，也不归入读写失败。
///
/// 信息是固定的英文句子，不带上游错误的原文：它可能含本机路径。
pub fn api_error(error: &GoalError) -> ApiError {
    match error {
        GoalError::Rejected(Rejection::NoGoal) => goal_error(
            StatusCode::NOT_FOUND,
            ApiErrorCode::NoCurrentGoal,
            "the session has no goal",
        ),
        GoalError::NoPendingReplacement | GoalError::PendingMismatch => goal_error(
            StatusCode::CONFLICT,
            ApiErrorCode::NoPendingReplacement,
            "there is no pending goal replacement to confirm",
        ),
        GoalError::Rejected(Rejection::NotActive) => goal_error(
            StatusCode::CONFLICT,
            ApiErrorCode::OnlyActiveCanPause,
            "only an active goal can be paused",
        ),
        GoalError::Rejected(Rejection::NotPaused) => goal_error(
            StatusCode::CONFLICT,
            ApiErrorCode::OnlyPausedCanResume,
            "only a paused goal can be resumed",
        ),
        // 预算触顶的目标要先提高或清除预算才能继续：对它执行恢复，或者给出的新预算不高于已用
        // token。辅助库只为这个类别允许 409，所以与“恢复一个不是暂停的目标”共用类别和状态码。
        GoalError::Rejected(Rejection::BudgetNotRaised) => goal_error(
            StatusCode::CONFLICT,
            ApiErrorCode::OnlyPausedCanResume,
            "the goal's budget is used up; raise or clear the budget before resuming it",
        ),
        // 确认替换时目标已经完成：按“对当前状态不成立”的冲突处理，不归入“请求的内容不合规”。
        GoalError::Rejected(Rejection::AlreadyComplete) => goal_error(
            StatusCode::CONFLICT,
            ApiErrorCode::Conflict,
            "the goal is already complete; set a new goal instead of replacing it",
        ),
        GoalError::Rejected(Rejection::Stale) => goal_error(
            StatusCode::CONFLICT,
            ApiErrorCode::Conflict,
            "the goal changed while it was being updated; try again",
        ),
        GoalError::Store(StoreError::Overwritten) => goal_error(
            StatusCode::CONFLICT,
            ApiErrorCode::Conflict,
            "the goal was overwritten by another writer; the change was not applied",
        ),
        GoalError::Store(_) => goal_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            ApiErrorCode::ServerError,
            "the goal could not be read or saved",
        ),
        GoalError::Rejected(_) => goal_error(
            StatusCode::BAD_REQUEST,
            ApiErrorCode::InvalidRequest,
            "the objective is empty or too long",
        ),
        // 以下四种：目标已经保存，只是运行没有启动。
        GoalError::Submit(SubmitError::Unavailable) => goal_error(
            StatusCode::SERVICE_UNAVAILABLE,
            ApiErrorCode::ServiceUnavailable,
            "the goal is saved, but the runtime is unavailable; no run was started",
        ),
        GoalError::Submit(SubmitError::OptionsConflict) => goal_error(
            StatusCode::CONFLICT,
            ApiErrorCode::Conflict,
            "the goal is saved, but the session's existing agent instance does not match the \
             identity a goal needs to start a run; no run was started. Reopen the session and \
             try again",
        ),
        // 目标写入之后、提交之前被清除：这次请求保存的目标已经不在了。它与配置冲突是同一类
        // 情况，客户端的处理方式相同：重新读取目标（`show`），再决定下一步。
        GoalError::Submit(SubmitError::Cleared) => goal_error(
            StatusCode::CONFLICT,
            ApiErrorCode::Conflict,
            "the goal was saved, but it was cleared before the run could be started; no run was \
             started",
        ),
        GoalError::Submit(SubmitError::Runtime(_)) => goal_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            ApiErrorCode::ServerError,
            "the goal is saved, but the runtime did not accept the request to start a run",
        ),
        GoalError::Submit(SubmitError::ContextUnavailable) => goal_error(
            StatusCode::SERVICE_UNAVAILABLE,
            ApiErrorCode::ServiceUnavailable,
            "the goal is saved, but the session message service is unavailable; no run was \\
             started",
        ),
        GoalError::Submit(SubmitError::ContextWrite) => goal_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            ApiErrorCode::ServerError,
            "the goal is saved, but its context attachment could not be written; no run was \\
             started",
        ),
    }
}
