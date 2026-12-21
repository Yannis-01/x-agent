//! goal 对外入口的测试：前半部分是目标更新事件的发布，后半部分是 HTTP 接口。
//!
//! `/goal` 命令的测试在 `goal_command.rs`。

#[path = "support/mod.rs"]
mod support;

use support::{Harness, sample_goal};

#[tokio::test]
async fn every_successful_write_publishes_the_goal_and_a_clear_publishes_an_empty_one() {
    let harness = Harness::new().await;
    let events = harness.record_goal_events().await;
    let service = harness.service();
    service
        .set(&"s".into(), "迁移到 Y", None, false)
        .await
        .unwrap();
    service.pause(&"s".into()).await.unwrap();
    service.resume(&"s".into()).await.unwrap();
    service.clear(&"s".into()).await.unwrap();
    let published = events.objectives();
    assert_eq!(published.len(), 4);
    assert_eq!(published[0].as_deref(), Some("迁移到 Y"));
    assert!(published[3].is_none());
}

#[tokio::test]
async fn a_replacement_request_does_not_publish_the_goal() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    let events = harness.record_goal_events().await;
    harness
        .service()
        .set(&"s".into(), "新目标", None, false)
        .await
        .unwrap();
    assert_eq!(events.count(), 0);
}

#[tokio::test]
async fn a_write_that_only_changes_the_counters_publishes_the_unchanged_objective() {
    // 只更新计数的那次写入（`revise`）也发布事件：它是续推监听器每一轮都会走的路径。
    let harness = Harness::new().with_goal(sample_goal()).await;
    let events = harness.record_goal_events().await;
    let revision = harness.goal().await.expect("the goal is readable").revision;
    harness
        .service()
        .revise(&"s".into(), revision, |goal| goal.idle_rounds = 3)
        .await
        .unwrap();
    assert_eq!(events.count(), 1);
    assert_eq!(events.objectives(), [Some("迁移到 Y".to_owned())]);
}

#[tokio::test]
async fn a_write_that_is_refused_publishes_nothing() {
    // 新建目标时写入被拒。
    let meta = FakeSessionMeta::new();
    meta.refuse_writes();
    let harness = Harness::new().with_meta(meta).await;
    let events = harness.record_goal_events().await;
    let error = harness
        .service()
        .set(&"s".into(), "迁移到 Y", None, false)
        .await
        .expect_err("the write is refused");
    assert!(matches!(error, GoalError::Store(_)), "{error:?}");
    assert_eq!(events.count(), 0);
}

#[tokio::test]
async fn a_change_to_an_existing_goal_that_is_refused_publishes_nothing() {
    // 修改现有目标时写入被拒：目标还是原来的样子，客户端不该收到一次“目标已更新”。
    let meta = FakeSessionMeta::new();
    meta.refuse_writes();
    let harness = Harness::new()
        .with_goal(sample_goal())
        .with_meta(meta)
        .await;
    let events = harness.record_goal_events().await;
    let error = harness
        .service()
        .pause(&"s".into())
        .await
        .expect_err("the write is refused");
    assert!(matches!(error, GoalError::Store(_)), "{error:?}");
    assert_eq!(events.count(), 0);
    assert_eq!(
        harness.goal().await.expect("the goal is kept").status,
        GoalStatus::Active
    );
}

#[tokio::test]
async fn an_event_carries_the_goal_and_names_its_session() {
    let harness = Harness::new().await;
    let events = harness.record_goal_events().await;
    let service = harness.service();
    service
        .set(&"s".into(), "迁移到 Y", None, false)
        .await
        .unwrap();
    service.clear(&"s".into()).await.unwrap();
    let published = events.events();
    assert_eq!(published.len(), 2);
    let created = serde_json::to_value(&published[0]).expect("the event serializes");
    let cleared = serde_json::to_value(&published[1]).expect("the event serializes");
    assert_eq!(created["type"], "session.goal.updated");
    // 事件编号是统一信封的 UUID：36 位、按时间有序（版本位 7）；同一会话的两次事件编号不同。
    assert!(
        created["uuid"].as_str().is_some_and(|uuid| {
            let lengths: Vec<usize> = uuid.split('-').map(str::len).collect();
            lengths == [8, 4, 4, 4, 12]
                && uuid.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
                && uuid.chars().nth(14) == Some('7')
        }),
        "the event id is a time-ordered UUID: {}",
        created["uuid"]
    );
    assert_ne!(created["uuid"], cleared["uuid"]);
    // 会话由信封外层命名：这是公开投影的路由事实。
    assert_eq!(created["session_id"], "s");
    assert_eq!(created["properties"]["sessionID"], "s");
    assert_eq!(created["properties"]["goal"]["objective"], "迁移到 Y");
    assert_eq!(cleared["session_id"], "s");
    assert_eq!(cleared["properties"]["sessionID"], "s");
    // 目标被清除时 `goal` 是 JSON 的 null，不是缺失的字段。
    assert!(cleared["properties"].get("goal").is_some());
    assert!(cleared["properties"]["goal"].is_null());
}

#[test]
fn an_event_is_read_back_from_json_by_its_wire_field_names() {
    // 契约类型不允许未知字段。字段名写错时（例如 `sessionId`），这段 JSON 无法反序列化。
    let event = serde_json::from_str::<EventSessionGoalUpdated>(
        r#"{
            "id": "evt_s_0",
            "type": "session.goal.updated",
            "properties": {
                "sessionID": "s",
                "goal": null
            }
        }"#,
    )
    .expect("the event is read back");
    assert_eq!(event.id, "evt_s_0");
    assert_eq!(event.properties.session_id, "s");
    assert!(event.properties.goal.is_none());
    assert_eq!(
        event.field_type,
        EventSessionGoalUpdatedType::SessionGoalUpdated
    );

    // 未知字段被拒绝：客户端多传的字段不会被悄悄接受。
    assert!(
        serde_json::from_str::<EventSessionGoalUpdated>(
            r#"{"id": "evt_s_0", "type": "session.goal.updated",
                "properties": {"sessionID": "s", "goal": null, "extra": 1}}"#
        )
        .is_err()
    );
}

#[test]
fn an_event_with_a_misspelled_session_field_is_not_read_back() {
    // 拼写错误不会被类型接受：`sessionId`（小写的 d）不是约定的字段名。
    assert!(
        serde_json::from_str::<EventSessionGoalUpdated>(
            r#"{"id": "evt_s_0", "type": "session.goal.updated",
                "properties": {"sessionId": "s", "goal": null}}"#
        )
        .is_err()
    );
}

// ---------------------------------------------------------------------------
// HTTP 接口
// ---------------------------------------------------------------------------

use agent_plugin_http::StatusCode;
use agent_runtime_contracts::execution_and_scheduling::AgentError;
use codeagent_plugin_execution_plans::goal::http::{GOAL_PATH, api_error, handle};
use codeagent_plugin_execution_plans::goal::service::{GoalError, SubmitError};
use codeagent_plugin_execution_plans::goal::state::{GoalStatus, OBJECTIVE_MAX_CHARS, Rejection};
use codeagent_plugin_execution_plans::goal::store::StoreError;
use core_wire::requests::session::{GoalActionRequest, GoalActionRequestAction};
use core_wire::responses::session::ThreadGoalValueStatus;
use goal_contracts::{EventSessionGoalUpdated, EventSessionGoalUpdatedType};
use support::{FakeRuntime, FakeSessionMeta, sample_goal_with_status};

fn action(
    action: GoalActionRequestAction,
    objective: Option<&str>,
    token_budget: Option<Option<i64>>,
    confirmed: Option<bool>,
) -> GoalActionRequest {
    GoalActionRequest {
        action,
        objective: objective.map(str::to_owned),
        token_budget,
        confirmed,
    }
}

fn show() -> GoalActionRequest {
    action(GoalActionRequestAction::Show, None, None, None)
}

#[tokio::test]
async fn show_returns_the_goal_or_null() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    let goal = handle(&harness.service(), &"s".into(), show())
        .await
        .unwrap();
    assert_eq!(goal.expect("the goal is returned").objective, "迁移到 Y");

    let harness = Harness::new().await;
    let goal = handle(&harness.service(), &"s".into(), show())
        .await
        .unwrap();
    assert!(goal.is_none());
}

#[tokio::test]
async fn a_different_objective_without_confirmation_returns_409_and_the_current_goal() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    let error = handle(
        &harness.service(),
        &"s".into(),
        action(GoalActionRequestAction::Set, Some("新目标"), None, None),
    )
    .await
    .unwrap_err();
    assert_eq!(error.status_code(), StatusCode::CONFLICT);
    assert_eq!(error.reason(), "session.goal.pending_replacement");
}

#[tokio::test]
async fn confirming_a_replacement_that_was_not_requested_returns_409() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    let error = handle(
        &harness.service(),
        &"s".into(),
        action(
            GoalActionRequestAction::Set,
            Some("新目标"),
            None,
            Some(true),
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(error.status_code(), StatusCode::CONFLICT);
    assert_eq!(error.reason(), "session.goal.no_pending_replacement");
}

#[tokio::test]
async fn pausing_a_goal_that_is_not_active_returns_409() {
    let harness = Harness::new()
        .with_goal(sample_goal_with_status(GoalStatus::Paused))
        .await;
    let error = handle(
        &harness.service(),
        &"s".into(),
        action(GoalActionRequestAction::Pause, None, None, None),
    )
    .await
    .unwrap_err();
    assert_eq!(error.status_code(), StatusCode::CONFLICT);
    assert_eq!(error.reason(), "session.goal.only_active_can_pause");
}

#[tokio::test]
async fn an_empty_objective_returns_400() {
    let harness = Harness::new().await;
    let error = handle(
        &harness.service(),
        &"s".into(),
        action(GoalActionRequestAction::Set, Some("  "), None, None),
    )
    .await
    .unwrap_err();
    assert_eq!(error.status_code(), StatusCode::BAD_REQUEST);
    assert_eq!(error.reason(), "session.goal.invalid_request");
}

/// 错误响应的 JSON 正文：`{"error": {...}}`。
async fn error_body(error: agent_plugin_http::ApiError) -> serde_json::Value {
    let response = axum::response::IntoResponse::into_response(error);
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("the error body is readable");
    serde_json::from_slice(&bytes).expect("the error body is JSON")
}

#[tokio::test]
async fn a_replacement_request_explains_how_to_confirm_in_the_terminal_and_over_http() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    let error = handle(
        &harness.service(),
        &"s".into(),
        action(
            GoalActionRequestAction::Set,
            Some("新目标"),
            Some(Some(5_000)),
            None,
        ),
    )
    .await
    .unwrap_err();
    let message = error_body(error).await["error"]["message"]
        .as_str()
        .expect("the error carries a message")
        .to_owned();
    // 确认所需的内容：当前的目标、新的目标，以及两种确认方式（终端里的命令和 HTTP 请求）。
    for expected in [
        "迁移到 Y",
        "新目标",
        "/goal --confirm --tokens 5000 新目标",
        "confirmed",
    ] {
        assert!(
            message.contains(expected),
            "the confirmation message is missing one of its parts"
        );
    }
    // 这次请求只记下了待替换的请求：目标没有变，也没有启动运行。
    assert_eq!(
        harness.goal().await.expect("the goal is kept").objective,
        "迁移到 Y"
    );
    assert_eq!(harness.submitted().len(), 0);
}

#[tokio::test]
async fn creating_a_goal_over_http_submits_a_continuation_message() {
    let harness = Harness::new().with_runtime(FakeRuntime::new()).await;
    let goal = handle(
        &harness.service(),
        &"s".into(),
        action(GoalActionRequestAction::Set, Some("迁移到 Y"), None, None),
    )
    .await
    .unwrap()
    .expect("the created goal is returned");
    assert_eq!(goal.status, ThreadGoalValueStatus::Active);
    assert_eq!(harness.submitted().len(), 1);
}

#[tokio::test]
async fn clearing_the_goal_returns_null_and_submits_nothing() {
    let harness = Harness::new()
        .with_goal(sample_goal())
        .with_runtime(FakeRuntime::new())
        .await;
    let goal = handle(
        &harness.service(),
        &"s".into(),
        action(GoalActionRequestAction::Clear, None, None, None),
    )
    .await
    .unwrap();
    assert!(goal.is_none());
    assert!(harness.goal().await.is_none());
    assert_eq!(harness.submitted().len(), 0);
}

#[tokio::test]
async fn clearing_when_there_is_no_goal_succeeds_with_null() {
    let harness = Harness::new().await;
    let goal = handle(
        &harness.service(),
        &"s".into(),
        action(GoalActionRequestAction::Clear, None, None, None),
    )
    .await
    .unwrap();
    assert!(goal.is_none());
}

#[tokio::test]
async fn an_operation_that_needs_a_goal_returns_404_when_there_is_none() {
    let harness = Harness::new().await;
    for request in [
        action(GoalActionRequestAction::Pause, None, None, None),
        action(GoalActionRequestAction::Resume, None, None, None),
        action(GoalActionRequestAction::Budget, None, Some(Some(500)), None),
    ] {
        let error = handle(&harness.service(), &"s".into(), request)
            .await
            .unwrap_err();
        assert_eq!(error.status_code(), StatusCode::NOT_FOUND);
        assert_eq!(error.reason(), "session.goal.not_found");
    }
}

#[tokio::test]
async fn resuming_a_goal_that_is_not_paused_returns_409() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    let error = handle(
        &harness.service(),
        &"s".into(),
        action(GoalActionRequestAction::Resume, None, None, None),
    )
    .await
    .unwrap_err();
    assert_eq!(error.status_code(), StatusCode::CONFLICT);
    assert_eq!(error.reason(), "session.goal.only_paused_can_resume");
}

#[tokio::test]
async fn resuming_a_budget_limited_goal_returns_409_and_names_the_reason() {
    // 预算触顶的目标要先提高或清除预算才能继续。直接恢复它时，说明的是“只有预算触顶的目标能在
    // 预算提高后继续”，而不是“目标文本为空或过长”。
    let mut limited = sample_goal_with_status(GoalStatus::BudgetLimited);
    limited.tokens_used = 1_000;
    let harness = Harness::new().with_goal(limited).await;
    let error = handle(
        &harness.service(),
        &"s".into(),
        action(GoalActionRequestAction::Resume, None, None, None),
    )
    .await
    .unwrap_err();
    assert_eq!(error.status_code(), StatusCode::CONFLICT);
    assert_eq!(error.reason(), "session.goal.only_paused_can_resume");
}

#[tokio::test]
async fn an_objective_that_is_too_long_returns_400() {
    let harness = Harness::new().await;
    let too_long = "长".repeat(OBJECTIVE_MAX_CHARS + 1);
    let error = handle(
        &harness.service(),
        &"s".into(),
        action(GoalActionRequestAction::Set, Some(&too_long), None, None),
    )
    .await
    .unwrap_err();
    assert_eq!(error.status_code(), StatusCode::BAD_REQUEST);
    assert_eq!(error.reason(), "session.goal.invalid_request");
    assert!(harness.goal().await.is_none());
}

#[tokio::test]
async fn set_without_an_objective_returns_400() {
    let harness = Harness::new().await;
    let error = handle(
        &harness.service(),
        &"s".into(),
        action(GoalActionRequestAction::Set, None, None, None),
    )
    .await
    .unwrap_err();
    assert_eq!(error.status_code(), StatusCode::BAD_REQUEST);
    assert_eq!(error.reason(), "session.goal.invalid_request");
}

#[tokio::test]
async fn a_negative_token_budget_returns_400() {
    let harness = Harness::new().await;
    let error = handle(
        &harness.service(),
        &"s".into(),
        action(
            GoalActionRequestAction::Set,
            Some("迁移到 Y"),
            Some(Some(-5)),
            None,
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(error.status_code(), StatusCode::BAD_REQUEST);
    assert_eq!(error.reason(), "session.goal.invalid_request");
    assert!(harness.goal().await.is_none());
}

#[tokio::test]
async fn budget_sets_and_clears_the_token_budget() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    let service = harness.service();
    let goal = handle(
        &service,
        &"s".into(),
        action(
            GoalActionRequestAction::Budget,
            None,
            Some(Some(2_000)),
            None,
        ),
    )
    .await
    .unwrap()
    .expect("the goal is returned");
    assert_eq!(goal.token_budget, Some(2_000.0));

    let goal = handle(
        &service,
        &"s".into(),
        action(GoalActionRequestAction::Budget, None, Some(None), None),
    )
    .await
    .unwrap()
    .expect("the goal is returned");
    assert!(goal.token_budget.is_none());
}

/// 一个 `set` 请求：目标文本是 `objective`，请求里的 `tokenBudget` 字段是 `token_budget`（外层为
/// `None` 表示请求里没有这个字段）。
fn set_action(
    objective: &str,
    token_budget: Option<Option<i64>>,
    confirmed: Option<bool>,
) -> GoalActionRequest {
    action(
        GoalActionRequestAction::Set,
        Some(objective),
        token_budget,
        confirmed,
    )
}

#[tokio::test]
async fn a_missing_token_budget_field_keeps_the_current_budget() {
    // 重新提交文本相同的目标，请求里没有 `tokenBudget` 字段：目标保留现有的预算。
    let harness = Harness::new().with_goal(sample_goal()).await;
    let goal = handle(
        &harness.service(),
        &"s".into(),
        set_action("迁移到 Y", None, None),
    )
    .await
    .unwrap()
    .expect("the goal is returned");
    assert_eq!(goal.token_budget, Some(1_000.0));
}

#[tokio::test]
async fn a_null_token_budget_clears_the_current_budget() {
    // 同一个请求带上 `"tokenBudget": null`：预算被清除。
    let harness = Harness::new().with_goal(sample_goal()).await;
    let goal = handle(
        &harness.service(),
        &"s".into(),
        set_action("迁移到 Y", Some(None), None),
    )
    .await
    .unwrap()
    .expect("the goal is returned");
    assert!(goal.token_budget.is_none());
}

#[tokio::test]
async fn a_completed_goal_is_not_updated_so_its_budget_is_not_carried_over() {
    // 现有目标已经完成：重新提交相同的文本是新建一个目标，不是更新它。请求里没有
    // `tokenBudget` 字段，新目标就没有预算，不沿用已完成的那个目标的预算。
    let mut complete = sample_goal_with_status(GoalStatus::Complete);
    complete.token_budget = Some(1_000);
    let harness = Harness::new()
        .with_goal(complete)
        .with_runtime(FakeRuntime::new())
        .await;
    let goal = handle(
        &harness.service(),
        &"s".into(),
        set_action("迁移到 Y", None, None),
    )
    .await
    .unwrap()
    .expect("the new goal is returned");
    assert_eq!(goal.status, ThreadGoalValueStatus::Active);
    assert!(
        goal.token_budget.is_none(),
        "a completed goal is not updated, so its budget is not carried over"
    );
}

#[tokio::test]
async fn a_replacement_requested_without_a_budget_is_confirmed_without_one() {
    // 请求替换时没有带预算：确认时同样不带，两次请求的内容才与待替换记录一致。
    let harness = Harness::new()
        .with_goal(sample_goal())
        .with_runtime(FakeRuntime::new())
        .await;
    let service = harness.service();
    let error = handle(&service, &"s".into(), set_action("新目标", None, None))
        .await
        .expect_err("the replacement needs confirmation");
    assert_eq!(error.status_code(), StatusCode::CONFLICT);
    let goal = handle(
        &service,
        &"s".into(),
        set_action("新目标", None, Some(true)),
    )
    .await
    .expect("the replacement is confirmed")
    .expect("the replaced goal is returned");
    assert_eq!(goal.objective, "新目标");
    assert!(
        goal.token_budget.is_none(),
        "the replacement was requested without a budget"
    );
    assert_eq!(harness.submitted().len(), 1);
}

#[tokio::test]
async fn a_replacement_is_confirmed_with_the_same_budget_it_was_requested_with() {
    let harness = Harness::new()
        .with_goal(sample_goal())
        .with_runtime(FakeRuntime::new())
        .await;
    let service = harness.service();
    handle(
        &service,
        &"s".into(),
        set_action("新目标", Some(Some(5_000)), None),
    )
    .await
    .expect_err("the replacement needs confirmation");
    let goal = handle(
        &service,
        &"s".into(),
        set_action("新目标", Some(Some(5_000)), Some(true)),
    )
    .await
    .expect("the replacement is confirmed")
    .expect("the replaced goal is returned");
    assert_eq!(goal.token_budget, Some(5_000.0));
}

#[tokio::test]
async fn a_budget_limited_goal_that_can_continue_after_a_new_budget_submits_a_run() {
    let mut limited = sample_goal_with_status(GoalStatus::BudgetLimited);
    limited.tokens_used = 1_000;
    let harness = Harness::new()
        .with_goal(limited)
        .with_runtime(FakeRuntime::new())
        .await;
    let goal = handle(
        &harness.service(),
        &"s".into(),
        action(
            GoalActionRequestAction::Budget,
            None,
            Some(Some(5_000)),
            None,
        ),
    )
    .await
    .unwrap()
    .expect("the goal is returned");
    assert_eq!(goal.status, ThreadGoalValueStatus::Active);
    assert_eq!(harness.submitted().len(), 1);
}

#[tokio::test]
async fn without_a_runtime_the_goal_is_created_and_the_answer_says_that_no_run_started() {
    let harness = Harness::new().await;
    let error = handle(
        &harness.service(),
        &"s".into(),
        action(GoalActionRequestAction::Set, Some("迁移到 Y"), None, None),
    )
    .await
    .unwrap_err();
    assert_eq!(error.status_code(), StatusCode::SERVICE_UNAVAILABLE);
    // goal 接口使用独立的 `session.goal` 错误码命名空间。
    assert_eq!(error.reason(), "session.goal.service_unavailable");
    // 目标已经创建成功，只是没有启动运行。
    assert_eq!(
        harness.goal().await.expect("the goal is kept").objective,
        "迁移到 Y"
    );
}

#[tokio::test]
async fn an_options_conflict_keeps_the_goal_and_says_why_no_run_started() {
    // Runtime 核对两项身份：实例标识，以及请求声明了的父代理标识。它们与会话已有的实例不一致
    // 时，Runtime 拒绝受理这条输入。
    let runtime = FakeRuntime::new();
    runtime.reject_next_submissions(1, AgentError::AgentOptionsConflict);
    let harness = Harness::new().with_runtime(runtime).await;
    let error = handle(
        &harness.service(),
        &"s".into(),
        action(GoalActionRequestAction::Set, Some("迁移到 Y"), None, None),
    )
    .await
    .unwrap_err();
    assert_eq!(error.status_code(), StatusCode::CONFLICT);
    assert_eq!(error.reason(), "session.goal.conflict");
    // 说明里写明目标已经保存，以及运行没有启动的原因。
    assert_eq!(
        error_body(error).await["error"]["message"]
            .as_str()
            .expect("a message"),
        "the goal is saved, but the session's existing agent instance does not match the \
         identity a goal needs to start a run; no run was started. Reopen the session and try \
         again"
    );
    assert_eq!(
        harness.goal().await.expect("the goal is kept").objective,
        "迁移到 Y"
    );
}

#[tokio::test]
async fn another_rejected_submission_is_a_server_error_and_keeps_the_goal() {
    let runtime = FakeRuntime::new();
    runtime.reject_next_submissions(1, AgentError::SessionNotFound);
    let harness = Harness::new().with_runtime(runtime).await;
    let error = handle(
        &harness.service(),
        &"s".into(),
        action(GoalActionRequestAction::Set, Some("迁移到 Y"), None, None),
    )
    .await
    .unwrap_err();
    assert_eq!(error.status_code(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(error.reason(), "session.goal.server_error");
    assert!(harness.goal().await.is_some(), "the created goal is kept");
}

#[tokio::test]
async fn a_goal_cleared_before_the_run_is_submitted_is_a_conflict() {
    // 目标写入成功之后、提交输入之前，目标在另一个入口被清除。这次请求保存的目标已经不在
    // 了：返回 409，客户端据此重新读取目标，而不是把它当成“从来没有目标”的 404。
    let meta = FakeSessionMeta::new();
    // 写入成功后的回读核对照常通过（放行 1 次）；之后业务接口为提交输入读取目标时，目标已经
    // 被清除了。
    meta.remove_after_next_write(1);
    let harness = Harness::new()
        .with_meta(meta)
        .with_runtime(FakeRuntime::new())
        .await;
    let error = handle(
        &harness.service(),
        &"s".into(),
        action(GoalActionRequestAction::Set, Some("迁移到 Y"), None, None),
    )
    .await
    .unwrap_err();
    assert_eq!(error.status_code(), StatusCode::CONFLICT);
    assert_eq!(error.reason(), "session.goal.conflict");
    assert_eq!(
        error_body(error).await["error"]["message"]
            .as_str()
            .expect("a message"),
        "the goal was saved, but it was cleared before the run could be started; no run was \
         started"
    );
    assert!(harness.goal().await.is_none(), "the goal was cleared");
    assert_eq!(harness.submitted().len(), 0);
}

#[tokio::test]
async fn a_write_that_fails_is_a_server_error() {
    let meta = FakeSessionMeta::new();
    meta.refuse_writes();
    let harness = Harness::new().with_meta(meta).await;
    let error = handle(
        &harness.service(),
        &"s".into(),
        action(GoalActionRequestAction::Set, Some("迁移到 Y"), None, None),
    )
    .await
    .unwrap_err();
    assert_eq!(error.status_code(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(error.reason(), "session.goal.server_error");
}

#[test]
fn every_goal_error_maps_to_an_allowed_status_and_category() {
    // 辅助库规定了每个类别允许的状态码，组合不被允许时构造会失败。这里把每一种映射都构造
    // 一遍：任何一处组合不合法，那一处就不是表中写的状态码。
    let cases: Vec<(GoalError, StatusCode, &str)> = vec![
        (
            GoalError::Rejected(Rejection::NoGoal),
            StatusCode::NOT_FOUND,
            "session.goal.not_found",
        ),
        (
            GoalError::NoPendingReplacement,
            StatusCode::CONFLICT,
            "session.goal.no_pending_replacement",
        ),
        (
            GoalError::PendingMismatch,
            StatusCode::CONFLICT,
            "session.goal.no_pending_replacement",
        ),
        (
            GoalError::Rejected(Rejection::NotActive),
            StatusCode::CONFLICT,
            "session.goal.only_active_can_pause",
        ),
        (
            GoalError::Rejected(Rejection::NotPaused),
            StatusCode::CONFLICT,
            "session.goal.only_paused_can_resume",
        ),
        (
            GoalError::Rejected(Rejection::BudgetNotRaised),
            StatusCode::CONFLICT,
            "session.goal.only_paused_can_resume",
        ),
        (
            GoalError::Rejected(Rejection::AlreadyComplete),
            StatusCode::CONFLICT,
            "session.goal.conflict",
        ),
        (
            GoalError::Rejected(Rejection::Stale),
            StatusCode::CONFLICT,
            "session.goal.conflict",
        ),
        (
            GoalError::Store(StoreError::Overwritten),
            StatusCode::CONFLICT,
            "session.goal.conflict",
        ),
        (
            GoalError::Store(StoreError::Persist),
            StatusCode::INTERNAL_SERVER_ERROR,
            "session.goal.server_error",
        ),
        (
            GoalError::Submit(SubmitError::Unavailable),
            StatusCode::SERVICE_UNAVAILABLE,
            "session.goal.service_unavailable",
        ),
        (
            GoalError::Submit(SubmitError::OptionsConflict),
            StatusCode::CONFLICT,
            "session.goal.conflict",
        ),
        (
            GoalError::Submit(SubmitError::Runtime(AgentError::SessionNotFound)),
            StatusCode::INTERNAL_SERVER_ERROR,
            "session.goal.server_error",
        ),
        (
            GoalError::Submit(SubmitError::Cleared),
            StatusCode::CONFLICT,
            "session.goal.conflict",
        ),
        (
            GoalError::Submit(SubmitError::ContextUnavailable),
            StatusCode::SERVICE_UNAVAILABLE,
            "session.goal.service_unavailable",
        ),
        (
            GoalError::Submit(SubmitError::ContextWrite),
            StatusCode::INTERNAL_SERVER_ERROR,
            "session.goal.server_error",
        ),
    ];
    for (error, status, reason) in cases {
        let mapped = api_error(&error);
        assert_eq!(mapped.status_code(), status, "{error:?}");
        assert_eq!(mapped.reason(), reason, "{error:?}");
    }
}

#[test]
fn the_route_is_the_versioned_session_goal_path() {
    assert_eq!(GOAL_PATH, "/api/v2/session/{session_id}/goal");
}
