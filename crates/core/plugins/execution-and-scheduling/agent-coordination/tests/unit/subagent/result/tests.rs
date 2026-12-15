//! `ResultLayer` 的行为：台账登记、终态通知去重、结果投影、批量等待、列表与摘要截断。
//!
//! 结果层只读写进程内台账（门控），不调用上游服务，因此这些用例全部通过
//! `src/subagent/result.rs` 里的 `#[cfg(test)]` + `#[path]` 入口挂进 lib 测试目标，不需要替身。
//!
//! 截断用例钉住边界（恰好等于上限、上限加一、多字节字符、上限为零）：通知预算的边界一旦
//! 差一个字符，调用方看到的摘要就会带上多余的省略号或被截掉一个字符。

use agent_runtime_contracts::execution_and_scheduling::AgentPresenter;
use std::time::Duration;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::subagent::{
    CallerContext, DispatchInput, SubagentForm, SubagentMetadata,
};

use super::*;
use crate::config::GateSettings;

/// 元数据存储替身：结果层用例只验证台账行为，终态回写在这里是 no-op。
struct NoMetadata;

impl SubagentMetadataStore for NoMetadata {
    fn write_metadata<'a>(
        &'a self,
        _location: &'a SubagentMetadataLocation,
        _metadata: SubagentMetadata,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>> {
        Box::pin(async { Ok(()) })
    }

    fn read_metadata<'a>(
        &'a self,
        _location: &'a SubagentMetadataLocation,
    ) -> BoxFuture<'a, Result<Option<SubagentMetadata>, AgentCoordinationError>> {
        Box::pin(async { Ok(None) })
    }
}

/// 记录型元数据存储替身：保存最后一次写入，供终态回写断言。
#[derive(Clone, Default)]
struct RecordingMetadata {
    /// `(父会话, 子代理)` 到最新一份元数据。
    records: Arc<std::sync::Mutex<std::collections::HashMap<(String, String), SubagentMetadata>>>,
}

impl RecordingMetadata {
    /// 预先写下一份派发时的身份元数据。
    fn insert(&self, location: &SubagentMetadataLocation, metadata: SubagentMetadata) {
        self.records
            .lock()
            .expect("records lock")
            .insert(key(location), metadata);
    }

    /// 读回一份元数据。
    fn get(&self, location: &SubagentMetadataLocation) -> Option<SubagentMetadata> {
        self.records
            .lock()
            .expect("records lock")
            .get(&key(location))
            .cloned()
    }
}

/// 替身内部的键：父会话与子代理标识。
fn key(location: &SubagentMetadataLocation) -> (String, String) {
    (
        location.parent_session_id.to_string(),
        location.agent_id.to_string(),
    )
}

impl SubagentMetadataStore for RecordingMetadata {
    fn write_metadata<'a>(
        &'a self,
        location: &'a SubagentMetadataLocation,
        metadata: SubagentMetadata,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>> {
        Box::pin(async move {
            self.insert(location, metadata);
            Ok(())
        })
    }

    fn read_metadata<'a>(
        &'a self,
        location: &'a SubagentMetadataLocation,
    ) -> BoxFuture<'a, Result<Option<SubagentMetadata>, AgentCoordinationError>> {
        Box::pin(async move { Ok(self.get(location)) })
    }
}

/// 构造一个只有台账、没有上游依赖的结果层。
fn layer() -> ResultLayer {
    ResultLayer::new(
        Arc::new(DispatchGate::new(GateSettings::from_pairs(&[]))),
        Arc::new(NoMetadata),
    )
}

/// 用例里的父会话：这些用例没有注入持久化台账，父会话只用于定位盘上的那份记录。
///
/// 计划里的父会话固定是 `parent`（见 [`plan`]），调用点因此不必重复拼它。
fn parent() -> SessionId {
    SessionId::from("parent")
}

/// 用例里的提交标识：记录里没有写回标识时，结算按“无法证伪”接受任何报告。
///
/// 需要区分“报告属于哪一次运行”的用例自行写回标识并用另一个值结算（见 `stale` 用例）。
fn submission() -> SubmissionId {
    SubmissionId::from("submission-1")
}

/// 另一个提交标识：用于构造“上一次运行的迟到报告”。
fn other_submission() -> SubmissionId {
    SubmissionId::from("submission-2")
}

/// 构造一条最小可用的派发计划：标识与父会话由参数给出。
fn plan(agent_id: &str, parent_session: &str) -> DispatchPlan {
    DispatchPlan {
        agent_id: AgentId::from(agent_id),
        caller: CallerContext {
            session_id: SessionId::from(parent_session),
            agent_id: AgentId::from("lead"),
            agent_type: None,
        },
        parent_session_id: SessionId::from(parent_session),
        parent_agent_id: Some(AgentId::from("lead")),
        depth: 1,
        form: SubagentForm::Sync,
        definition_name: "reviewer".to_owned(),
        system_prompt: "You review changes.".to_owned(),
        presenter: AgentPresenter {
            tool_policy: None,
            model: None,
            permission_mode: None,
            max_turns: None,

            ..AgentPresenter::default()
        },
        isolation: None,
        cwd: None,
        input: DispatchInput {
            description: "review".to_owned(),
            task_prompt: "review the diff".to_owned(),
            ..DispatchInput::default()
        },
    }
}

#[test]
fn a_text_at_the_limit_is_left_untouched() {
    let text = "a".repeat(RESULT_MAX_CHARS);

    // 恰好等于上限时既不截断也不加省略号：调用方据此区分“本来就这么长”和“被截过”。
    let truncated = truncate_tail(&text, RESULT_MAX_CHARS);
    assert_eq!(truncated, text);
    assert!(!truncated.contains('…'));
}

#[test]
fn a_text_one_over_the_limit_keeps_the_tail_with_a_marker() {
    let text = format!("{}{}", "head".repeat(3_000), "TAIL");

    let truncated = truncate_tail(&text, 100);
    assert!(truncated.ends_with("TAIL"), "the tail is what survives");
    assert!(truncated.starts_with('…'), "the marker says it was cut");
    assert_eq!(truncated.chars().count(), 100, "the marker counts too");
}

#[test]
fn truncation_counts_characters_not_bytes() {
    // 每个字符三字节：按字节截会切出无效的 UTF-8，按字符截不会。
    let text = "字".repeat(20);

    let truncated = truncate_tail(&text, 5);
    assert_eq!(truncated, "…字字字字");
    assert_eq!(truncated.chars().count(), 5);
}

#[test]
fn a_zero_limit_truncates_to_nothing() {
    assert_eq!(truncate_tail("abcdef", 0), "");
    assert_eq!(truncate_tail("", 0), "");
}

#[tokio::test]
async fn registering_a_plan_inserts_a_pending_record() {
    let layer = layer();
    let plan = plan("agent-1", "parent");

    let task = layer
        .register(plan.clone())
        .await
        .expect("the ledger accepts a fresh plan");

    // 计划里的字段原样投影：结果层不另外改写身份、形态或描述。
    assert_eq!(task.agent_id, plan.agent_id);
    assert_eq!(task.parent_session_id, plan.parent_session_id);
    assert_eq!(task.parent_agent_id, plan.parent_agent_id);
    assert_eq!(task.agent_type, plan.input.agent_type);
    assert_eq!(task.description, plan.input.description);
    assert_eq!(task.form, plan.form);
    assert_eq!(task.status, SubagentStatus::Pending);
    assert_eq!(task.created_at, task.updated_at);
    assert!(task.submission_id.is_none());
    assert!(task.terminal_at.is_none());

    let result = layer
        .get_result(&parent(), &plan.agent_id)
        .await
        .expect("a result");
    assert_eq!(result.status, SubagentStatus::Pending);
    assert!(result.task_id.is_none(), "no task runtime was involved");
    assert!(
        result.output_path.is_none(),
        "the result layer never learns the output location"
    );
    assert!(result.usage.is_none(), "the ledger stores no usage");
    assert!(result.error_type.is_none());
    assert!(result.terminal_at.is_none());
}

#[tokio::test]
async fn notifying_a_missing_record_reports_agent_not_found() {
    let layer = layer();

    let error = layer
        .notify_terminal(
            &AgentId::from("ghost"),
            SubagentStatus::Completed,
            Some("ok"),
        )
        .await
        .expect_err("an unregistered agent has no record to update");
    assert_eq!(error.code(), "agent_not_found");
}

#[tokio::test]
async fn asking_for_a_missing_result_reports_agent_not_found() {
    let layer = layer();

    let error = layer
        .get_result(&parent(), &AgentId::from("ghost"))
        .await
        .expect_err("an unregistered agent has no result");
    assert_eq!(error.code(), "agent_not_found");
}

#[tokio::test]
async fn a_non_terminal_status_is_refused_as_internal() {
    let layer = layer();
    let plan = plan("agent-1", "parent");
    layer.register(plan.clone()).await.expect("a record");

    for status in [SubagentStatus::Pending, SubagentStatus::Running] {
        let error = layer
            .notify_terminal(&plan.agent_id, status, None)
            .await
            .expect_err("only terminal statuses may be notified");
        assert_eq!(error.code(), "internal");
    }

    // 被拒绝的调用不改台账：记录仍是 Pending，也没有终态时间。
    let stored = layer
        .get_result(&parent(), &plan.agent_id)
        .await
        .expect("a result");
    assert_eq!(stored.status, SubagentStatus::Pending);
    assert!(stored.terminal_at.is_none());
}

#[tokio::test]
async fn the_first_terminal_notification_wins() {
    let layer = layer();
    let plan = plan("agent-1", "parent");
    layer.register(plan.clone()).await.expect("a record");

    layer
        .notify_terminal(&plan.agent_id, SubagentStatus::Completed, Some("ok"))
        .await
        .expect("the first terminal notification is stored");
    let first = layer.gate.record(&plan.agent_id).expect("a record");

    layer
        .notify_terminal(&plan.agent_id, SubagentStatus::Failed, Some("boom"))
        .await
        .expect("a repeated notification is a no-op, not an error");
    let second = layer
        .get_result(&parent(), &plan.agent_id)
        .await
        .expect("a result");
    let after = layer.gate.record(&plan.agent_id).expect("a record");

    assert_eq!(second.status, SubagentStatus::Completed);
    assert_eq!(second.summary.as_deref(), Some("ok"));
    assert_eq!(after.updated_at, first.updated_at);
    assert_eq!(after.terminal_at, first.terminal_at);
}

#[tokio::test]
async fn a_long_summary_is_stored_truncated_keeping_the_tail() {
    let layer = layer();
    let plan = plan("agent-1", "parent");
    layer.register(plan.clone()).await.expect("a record");

    let long = format!("{}{}", "x".repeat(RESULT_MAX_CHARS), "TAIL");
    layer
        .notify_terminal(&plan.agent_id, SubagentStatus::Completed, Some(&long))
        .await
        .expect("a long summary is stored truncated");

    let stored = layer
        .get_result(&parent(), &plan.agent_id)
        .await
        .expect("a result")
        .summary
        .expect("a summary");
    assert!(stored.ends_with("TAIL"));
    assert_eq!(stored.chars().count(), RESULT_MAX_CHARS);
    assert!(stored.starts_with('…'));
}

#[tokio::test]
async fn a_terminal_record_keeps_its_error_type() {
    let layer = layer();
    let plan = plan("agent-1", "parent");
    layer.register(plan.clone()).await.expect("a record");

    // 台账里的失败类型由协调器写入（executor/coordinator 从上游错误码翻译）；结果层只透传。
    let mut record = layer.gate.record(&plan.agent_id).expect("a record");
    record.error_type = Some("rate_limit".to_owned());
    layer
        .gate
        .upsert_record(&record.plan.parent_session_id.clone(), record);

    layer
        .notify_terminal(&plan.agent_id, SubagentStatus::Failed, None)
        .await
        .expect("a failure is stored");

    let stored = layer
        .get_result(&parent(), &plan.agent_id)
        .await
        .expect("a result");
    assert_eq!(stored.status, SubagentStatus::Failed);
    assert_eq!(stored.error_type.as_deref(), Some("rate_limit"));
    assert!(stored.summary.is_none());
}

/// 记录按 `(父会话, 子代理)` 定位：内存里挂在别的父会话下的记录不属于这次查询。
///
/// 内存台账把记录按子代理标识挂在父会话分组里，而按标识的全局扫描会命中任何分组。若读取只看
/// 标识，一个父会话就能查询、等待、认领终止甚至续命另一个父会话的子代理——台账的父会话参数
/// 形同虚设，跨会话隔离也就无从谈起。
#[tokio::test]
async fn a_record_filed_under_another_parent_session_is_not_found() {
    let layer = layer();
    let foreign = plan("agent-1", "parent-b");
    layer.register(foreign.clone()).await.expect("a record");
    let asked = SessionId::from("parent-a");
    let agent_id = foreign.agent_id.clone();

    // 七个按父会话定位的入口都回答“这个父会话里没有这条记录”。
    let errors = [
        layer
            .get_result(&asked, &agent_id)
            .await
            .expect_err("a result is never read across parent sessions"),
        layer
            .record(&asked, &agent_id)
            .await
            .expect_err("a record is never read across parent sessions"),
        layer
            .wait_many(
                &asked,
                std::slice::from_ref(&agent_id),
                Some(Duration::ZERO),
            )
            .await
            .expect_err("waiting never crosses parent sessions"),
        layer
            .claim_termination(&asked, &agent_id)
            .await
            .expect_err("a termination claim never crosses parent sessions"),
        layer
            .release_termination(&asked, &agent_id)
            .await
            .expect_err("a claim release never crosses parent sessions"),
        layer
            .begin_resume(&asked, &agent_id)
            .await
            .expect_err("a resume claim never crosses parent sessions"),
        layer
            .settle_background(
                &asked,
                &agent_id,
                &submission(),
                SubagentStatus::Completed,
                Some("done"),
            )
            .await
            .expect_err("a settlement never crosses parent sessions"),
    ];
    for error in errors {
        assert_eq!(
            error.code(),
            "agent_not_found",
            "every parent-scoped entry point reports the record as missing: {error}"
        );
    }

    // 另一父会话下的记录没有被越界调用改动：既没有认领终止，也没有被重新打开。
    let untouched = layer
        .record(&SessionId::from("parent-b"), &agent_id)
        .await
        .expect("the record is still filed under its own parent session");
    assert_eq!(untouched.status, SubagentStatus::Pending);
    assert!(
        !untouched.terminating,
        "a claim from another parent session must not mark the record"
    );
    assert!(untouched.terminal_at.is_none());

    // 终止链路用归属判定把“没权限”与“不存在”分开：它只回答布尔事实，不交出记录内容。
    assert!(
        layer.is_owned_by_another_session(&asked, &agent_id).await,
        "a record filed under another parent session is not the caller's"
    );
    assert!(
        !layer
            .is_owned_by_another_session(&SessionId::from("parent-b"), &agent_id)
            .await,
        "the owning parent session is not a foreign session"
    );
    assert!(
        !layer
            .is_owned_by_another_session(&asked, &AgentId::from("ghost"))
            .await,
        "an unregistered agent is filed nowhere"
    );
}

#[tokio::test]
async fn waiting_on_an_unknown_agent_is_agent_not_found() {
    let layer = layer();

    let error = layer
        .wait_many(&parent(), &[AgentId::from("ghost")], Some(Duration::ZERO))
        .await
        .expect_err("waiting on an unregistered agent is a caller bug");
    assert_eq!(error.code(), "agent_not_found");
}

#[tokio::test]
async fn waiting_on_no_agents_returns_immediately() {
    let layer = layer();

    let results = layer
        .wait_many(&parent(), &[], Some(Duration::from_secs(5)))
        .await
        .expect("an empty wait is a no-op");
    assert!(results.is_empty());
}

#[tokio::test]
async fn waiting_returns_early_when_every_record_is_terminal() {
    let layer = layer();
    let first = plan("agent-1", "parent");
    let second = plan("agent-2", "parent");
    for plan in [&first, &second] {
        layer.register(plan.clone()).await.expect("a record");
        layer
            .notify_terminal(&plan.agent_id, SubagentStatus::Completed, Some("ok"))
            .await
            .expect("a terminal notification");
    }

    let started = Instant::now();
    let results = layer
        .wait_many(
            &parent(),
            &[first.agent_id.clone(), second.agent_id.clone()],
            Some(Duration::from_secs(30)),
        )
        .await
        .expect("both are terminal");

    assert_eq!(results.len(), 2);
    // 早返回路径只取一次快照、不进入轮询；因此这里不断言精确耗时（那会随机器负载抖动），
    // 只排除“已经睡过好几轮”的情况。
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "an already-terminal batch returns without several polls"
    );
}

#[tokio::test]
async fn waiting_returns_the_current_snapshots_on_timeout() {
    let layer = layer();
    let completed = plan("agent-1", "parent");
    let pending = plan("agent-2", "parent");
    for plan in [&completed, &pending] {
        layer.register(plan.clone()).await.expect("a record");
    }
    layer
        .notify_terminal(&completed.agent_id, SubagentStatus::Completed, Some("ok"))
        .await
        .expect("a terminal notification");

    let started = Instant::now();
    let results = layer
        .wait_many(
            &parent(),
            &[completed.agent_id.clone(), pending.agent_id.clone()],
            Some(Duration::from_millis(60)),
        )
        .await
        .expect("a timeout is not an error");

    // 超时返回当前快照：调用方自己决定继续等还是放弃，本层不把“还没好”报成失败。
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].status, SubagentStatus::Completed);
    assert_eq!(results[1].status, SubagentStatus::Pending);
    assert!(results[1].terminal_at.is_none());
    assert!(started.elapsed() >= Duration::from_millis(50));
}

#[tokio::test]
async fn waiting_observes_a_terminal_that_arrives_while_polling() {
    let layer = Arc::new(layer());
    let plan = plan("agent-1", "parent");
    layer.register(plan.clone()).await.expect("a record");

    let notifier = Arc::clone(&layer);
    let agent_id = plan.agent_id.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        notifier
            .notify_terminal(&agent_id, SubagentStatus::Completed, Some("late"))
            .await
            .expect("a terminal notification");
    });

    let results = layer
        .wait_many(
            &parent(),
            std::slice::from_ref(&plan.agent_id),
            Some(Duration::from_secs(5)),
        )
        .await
        .expect("the late terminal is observed");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].status, SubagentStatus::Completed);
    assert_eq!(results[0].summary.as_deref(), Some("late"));
}

#[tokio::test]
async fn listing_only_returns_the_asked_parent_session_in_creation_order() {
    let layer = layer();
    let first = plan("agent-a", "parent-a");
    let other = plan("agent-z", "parent-b");
    let second = plan("agent-b", "parent-a");
    layer.register(first.clone()).await.expect("a record");
    layer.register(other.clone()).await.expect("a record");
    layer.register(second.clone()).await.expect("a record");

    let listed = layer
        .list(&SessionId::from("parent-a"))
        .await
        .expect("a list");

    let ids: Vec<AgentId> = listed.iter().map(|task| task.agent_id.clone()).collect();
    assert_eq!(
        ids,
        vec![first.agent_id.clone(), second.agent_id.clone()],
        "only the asked parent's records, in creation order"
    );
    assert!(
        listed
            .windows(2)
            .all(|pair| pair[0].created_at <= pair[1].created_at),
        "records come back sorted by creation time"
    );
    assert!(
        layer
            .list(&SessionId::from("parent-unknown"))
            .await
            .expect("a list")
            .is_empty(),
        "a session with no records lists nothing"
    );
}

#[tokio::test]
async fn a_terminal_status_without_a_timestamp_still_counts_as_terminal() {
    let layer = layer();
    let plan = plan("agent-1", "parent");
    layer.register(plan.clone()).await.expect("a record");

    // 直接写入 `Completed` 但不带终态时间（协调器或后续任务的写法）：只看时间戳会让这条记录
    // 被后到的通知改写。
    let mut record = layer.gate.record(&plan.agent_id).expect("a record");
    record.status = SubagentStatus::Completed;
    let parent_session = record.plan.parent_session_id.clone();
    layer.gate.upsert_record(&parent_session, record);

    layer
        .notify_terminal(&plan.agent_id, SubagentStatus::Failed, Some("boom"))
        .await
        .expect("a duplicate notification is a no-op");

    let stored = layer
        .get_result(&parent(), &plan.agent_id)
        .await
        .expect("a result");
    assert_eq!(stored.status, SubagentStatus::Completed);
    assert!(stored.terminal_at.is_none());
    assert!(stored.summary.is_none());
}

#[tokio::test]
async fn waiting_returns_early_for_a_terminal_status_without_a_timestamp() {
    let layer = layer();
    let plan = plan("agent-1", "parent");
    layer.register(plan.clone()).await.expect("a record");
    let mut record = layer.gate.record(&plan.agent_id).expect("a record");
    record.status = SubagentStatus::Terminated;
    let parent_session = record.plan.parent_session_id.clone();
    layer.gate.upsert_record(&parent_session, record);

    let waited = layer
        .wait_many(
            &parent(),
            std::slice::from_ref(&plan.agent_id),
            Some(Duration::from_secs(30)),
        )
        .await
        .expect("a terminal status ends the wait");

    assert_eq!(waited.len(), 1);
    assert_eq!(waited[0].status, SubagentStatus::Terminated);
}

#[test]
fn an_oversized_timeout_saturates_instead_of_waiting_forever() {
    assert!(deadline_of(None).is_none(), "no timeout means no deadline");
    assert!(
        deadline_of(Some(Duration::from_secs(1))).is_some(),
        "a normal timeout produces a deadline"
    );
    assert!(
        deadline_of(Some(Duration::MAX)).is_some(),
        "an overflowing timeout still produces a deadline"
    );
}

#[tokio::test]
async fn resuming_claims_a_terminal_record_until_it_is_terminal_again() {
    let layer = layer();
    let plan = plan("agent-1", "parent");
    layer.register(plan.clone()).await.expect("a record");
    layer
        .notify_terminal(&plan.agent_id, SubagentStatus::Failed, Some("boom"))
        .await
        .expect("a terminal notification");
    let mut record = layer.gate.record(&plan.agent_id).expect("a record");
    record.error_type = Some("rate_limit".to_owned());
    let parent_session = record.plan.parent_session_id.clone();
    layer.gate.upsert_record(&parent_session, record);

    layer
        .begin_resume(&parent(), &plan.agent_id)
        .await
        .expect("a terminal record can be claimed");
    let claimed = layer.gate.record(&plan.agent_id).expect("a record");
    assert_eq!(claimed.status, SubagentStatus::Running);
    assert!(
        claimed.terminal_at.is_none(),
        "the old terminal time is gone"
    );
    assert!(claimed.summary.is_none(), "the old summary is gone");
    assert_eq!(
        claimed.error_type.as_deref(),
        Some("rate_limit"),
        "the failure classification survives the claim"
    );

    // 第二次续命在占位期间被拒绝：同一身份上不会开出两条运行。
    let error = layer
        .begin_resume(&parent(), &plan.agent_id)
        .await
        .expect_err("a running record cannot be claimed twice");
    assert_eq!(error.code(), "internal");
    assert!(
        error
            .to_string()
            .contains("the subagent is already running")
    );

    // 收场之后可以再次续命。
    layer
        .notify_terminal(&plan.agent_id, SubagentStatus::Completed, Some("ok"))
        .await
        .expect("the claimed run finishes");
    layer
        .begin_resume(&parent(), &plan.agent_id)
        .await
        .expect("a finished record can be claimed again");
}

#[tokio::test]
async fn resuming_an_unknown_record_reports_agent_not_found() {
    let layer = layer();

    let error = layer
        .begin_resume(&parent(), &AgentId::from("ghost"))
        .await
        .expect_err("an unregistered agent cannot be claimed");
    assert_eq!(error.code(), "agent_not_found");
}

#[tokio::test]
async fn classifying_clears_or_replaces_the_failure_type() {
    let layer = layer();
    let plan = plan("agent-1", "parent");
    layer.register(plan.clone()).await.expect("a record");
    layer
        .notify_terminal(&plan.agent_id, SubagentStatus::Failed, Some("boom"))
        .await
        .expect("a terminal notification");

    layer
        .classify(&plan.agent_id, Some("start_failed"))
        .await
        .expect("a record can be classified");
    let classified = layer
        .get_result(&parent(), &plan.agent_id)
        .await
        .expect("a result");
    assert_eq!(classified.error_type.as_deref(), Some("start_failed"));

    // 成功收场后必须清空：一次成功的运行不该带着失败类型。
    layer
        .classify(&plan.agent_id, None)
        .await
        .expect("a record can be cleared");
    let cleared = layer
        .get_result(&parent(), &plan.agent_id)
        .await
        .expect("a result");
    assert!(cleared.error_type.is_none());
}

/// 协调器新增的三个入口沿用同一条失败约定：没有记录就是 `AgentNotFound`。
#[tokio::test]
async fn the_coordinator_entries_report_agent_not_found_for_an_unknown_agent() {
    let layer = layer();
    let ghost = AgentId::from("ghost");

    let error = layer
        .record(&parent(), &ghost)
        .await
        .expect_err("no record");
    assert_eq!(error.code(), "agent_not_found");

    let error = layer
        .attach_task(&ghost, TaskId::new("task-1"))
        .await
        .expect_err("no record");
    assert_eq!(error.code(), "agent_not_found");

    let error = layer
        .classify_failure(&ghost, Some("runtime"))
        .await
        .expect_err("no record");
    assert_eq!(error.code(), "agent_not_found");
}

/// 受理后台任务时记录从 `Pending` 推到 `Running`，并写下任务编号与新的更新时间（裁决 51）。
#[tokio::test]
async fn attaching_a_task_moves_a_pending_record_to_running() {
    let layer = layer();
    let plan = plan("agent-1", "parent");
    layer.register(plan.clone()).await.expect("a record");
    let pending = layer
        .record(&parent(), &plan.agent_id)
        .await
        .expect("a record");
    assert_eq!(pending.status, SubagentStatus::Pending);
    assert!(pending.task_id.is_none());

    layer
        .attach_task(&plan.agent_id, TaskId::new("task-7"))
        .await
        .expect("the task is attached");

    let running = layer
        .record(&parent(), &plan.agent_id)
        .await
        .expect("a record");
    assert_eq!(
        running.status,
        SubagentStatus::Running,
        "an accepted asynchronous run is running, not pending"
    );
    assert_eq!(running.task_id.as_ref().map(TaskId::as_str), Some("task-7"));
    assert!(
        running.updated_at >= pending.updated_at,
        "attaching the task refreshes the update time"
    );

    // 结果视图与记录同源：查询不会把正在跑的后台子代理报成 `Pending`。
    let result = layer
        .get_result(&parent(), &plan.agent_id)
        .await
        .expect("a result");
    assert_eq!(result.status, SubagentStatus::Running);
    assert_eq!(result.task_id.as_ref().map(TaskId::as_str), Some("task-7"));
}

#[tokio::test]
async fn claiming_an_already_terminal_record_returns_its_status() {
    let layer = layer();
    let plan = plan("agent-1", "parent");
    layer.register(plan.clone()).await.expect("a record");
    layer
        .notify_terminal(&plan.agent_id, SubagentStatus::Completed, Some("done"))
        .await
        .expect("the first terminal is stored");

    // 已经收场：认领返回既有终态，且不会把记录标成“终止中”。
    let claim = layer
        .claim_termination(&parent(), &plan.agent_id)
        .await
        .expect("the record exists");
    assert_eq!(
        claim,
        TerminationClaim::AlreadyTerminal(SubagentStatus::Completed)
    );
    let record = layer
        .record(&parent(), &plan.agent_id)
        .await
        .expect("a record");
    assert!(!record.terminating, "a settled record is never claimed");
}

#[tokio::test]
async fn settling_a_claimed_record_writes_terminated_and_ignores_the_report() {
    let layer = layer();
    let plan = plan("agent-1", "parent");
    layer.register(plan.clone()).await.expect("a record");

    // 终止方先认领；随后运行报告到达，收场仍必须是 `Terminated`。
    assert_eq!(
        layer
            .claim_termination(&parent(), &plan.agent_id)
            .await
            .expect("the record exists"),
        TerminationClaim::Claimed
    );
    let settlement = layer
        .settle_background(
            &parent(),
            &plan.agent_id,
            &submission(),
            SubagentStatus::Completed,
            Some("done"),
        )
        .await
        .expect("the record exists");
    assert_eq!(settlement, BackgroundSettlement::Terminated);

    let record = layer
        .record(&parent(), &plan.agent_id)
        .await
        .expect("a record");
    assert_eq!(record.status, SubagentStatus::Terminated);
    assert_eq!(record.summary.as_deref(), Some("terminated by caller"));
    assert!(record.terminal_at.is_some());

    // 首终态生效：再结算一次是 no-op，返回“已经收场”，摘要不被运行报告改写。
    let again = layer
        .settle_background(
            &parent(),
            &plan.agent_id,
            &submission(),
            SubagentStatus::Failed,
            Some("boom"),
        )
        .await
        .expect("the record exists");
    assert_eq!(again, BackgroundSettlement::AlreadyTerminal);
    let record = layer
        .record(&parent(), &plan.agent_id)
        .await
        .expect("a record");
    assert_eq!(record.status, SubagentStatus::Terminated);
    assert_eq!(record.summary.as_deref(), Some("terminated by caller"));
}

#[tokio::test]
async fn settling_an_unclaimed_record_writes_the_report_status() {
    let layer = layer();
    let plan = plan("agent-1", "parent");
    layer.register(plan.clone()).await.expect("a record");

    let settlement = layer
        .settle_background(
            &parent(),
            &plan.agent_id,
            &submission(),
            SubagentStatus::Failed,
            Some("boom"),
        )
        .await
        .expect("the record exists");
    assert_eq!(settlement, BackgroundSettlement::Reported);

    let record = layer
        .record(&parent(), &plan.agent_id)
        .await
        .expect("a record");
    assert_eq!(record.status, SubagentStatus::Failed);
    assert_eq!(record.summary.as_deref(), Some("boom"));
    assert!(record.terminal_at.is_some());
}

#[tokio::test]
async fn a_report_from_a_previous_run_is_stale_and_writes_nothing() {
    let layer = layer();
    let plan = plan("agent-1", "parent");
    layer.register(plan.clone()).await.expect("a record");
    // 记录属于“当前这次运行”：续命写回了新的提交标识。
    layer
        .attach_submission(&plan.agent_id, submission().as_str())
        .await
        .expect("a record");

    // 上一次运行的监控此刻才醒来，手里拿的是旧报告。
    let settlement = layer
        .settle_background(
            &parent(),
            &plan.agent_id,
            &other_submission(),
            SubagentStatus::Completed,
            Some("old run"),
        )
        .await
        .expect("the record exists");

    assert_eq!(
        settlement,
        BackgroundSettlement::Stale,
        "a report that does not name the current submission cannot settle it"
    );
    let record = layer
        .record(&parent(), &plan.agent_id)
        .await
        .expect("a record");
    assert!(
        !record_is_terminal(&record),
        "a stale report must not end the current run"
    );
    assert_eq!(record.summary, None);
    assert_eq!(
        record.submission_id.as_deref(),
        Some(submission().as_str()),
        "the record keeps the submission of the run it belongs to"
    );
}

#[tokio::test]
async fn begin_resume_clears_the_termination_claim() {
    let layer = layer();
    let plan = plan("agent-1", "parent");
    layer.register(plan.clone()).await.expect("a record");
    assert_eq!(
        layer
            .claim_termination(&parent(), &plan.agent_id)
            .await
            .expect("the record exists"),
        TerminationClaim::Claimed
    );
    layer
        .notify_terminal(
            &plan.agent_id,
            SubagentStatus::Terminated,
            Some("terminated by caller"),
        )
        .await
        .expect("the termination is stored");

    // 续命是同一身份上的新一次运行：上一次运行的终止认领不能继承，否则监控台账会立刻把新运行
    // 结算成 `Terminated`。
    layer
        .begin_resume(&parent(), &plan.agent_id)
        .await
        .expect("a settled record can be resumed");
    let record = layer
        .record(&parent(), &plan.agent_id)
        .await
        .expect("a record");
    assert_eq!(record.status, SubagentStatus::Running);
    assert!(!record.terminating, "the claim belongs to the previous run");
    assert!(record.terminal_at.is_none());
    assert!(record.summary.is_none());
}

#[tokio::test]
async fn releasing_a_claim_only_touches_a_record_that_is_still_live() {
    let layer = layer();
    let plan = plan("agent-1", "parent");
    layer.register(plan.clone()).await.expect("a record");

    // 未收场的记录：回滚生效。
    assert_eq!(
        layer
            .claim_termination(&parent(), &plan.agent_id)
            .await
            .expect("the record exists"),
        TerminationClaim::Claimed
    );
    layer
        .release_termination(&parent(), &plan.agent_id)
        .await
        .expect("the record exists");
    assert!(
        !layer
            .record(&parent(), &plan.agent_id)
            .await
            .expect("a record")
            .terminating,
        "a failed termination releases its claim"
    );

    // 已经收场的记录：回滚不生效（认领属于已经发生的终止）。
    assert_eq!(
        layer
            .claim_termination(&parent(), &plan.agent_id)
            .await
            .expect("the record exists"),
        TerminationClaim::Claimed
    );
    layer
        .notify_terminal(
            &plan.agent_id,
            SubagentStatus::Terminated,
            Some("terminated by caller"),
        )
        .await
        .expect("the termination is stored");
    layer
        .release_termination(&parent(), &plan.agent_id)
        .await
        .expect("the record exists");
    let record = layer
        .record(&parent(), &plan.agent_id)
        .await
        .expect("a record");
    assert_eq!(record.status, SubagentStatus::Terminated);
    assert!(
        record.terminating,
        "a settled record keeps the claim it was terminated under"
    );
}

#[tokio::test]
async fn a_terminal_notification_writes_the_status_and_end_time_to_metadata() {
    let metadata = Arc::new(RecordingMetadata::default());
    let layer = ResultLayer::new(
        Arc::new(DispatchGate::new(GateSettings::from_pairs(&[]))),
        metadata.clone(),
    );
    let plan = plan("agent-1", "parent-1");
    layer.register(plan.clone()).await.expect("a record");

    // 派发时已经写下的身份元数据：结果层只补终态，不能把身份字段清掉。
    let location = SubagentMetadataLocation {
        parent_session_id: SessionId::from("parent-1"),
        agent_id: AgentId::from("agent-1"),
    };
    let started = Utc::now();
    metadata.insert(
        &location,
        SubagentMetadata {
            agent_type: Some("reviewer".to_owned()),
            parent_session_id: Some(SessionId::from("parent-1")),
            start_time: Some(started),
            ..SubagentMetadata::default()
        },
    );

    layer
        .notify_terminal(&plan.agent_id, SubagentStatus::Completed, Some("done"))
        .await
        .expect("the terminal state is stored");

    let written = metadata.get(&location).expect("the metadata file exists");
    assert_eq!(written.status, Some(SubagentStatus::Completed));
    assert!(written.end_time.is_some());
    assert_eq!(written.agent_type.as_deref(), Some("reviewer"));
    assert_eq!(written.start_time, Some(started));
}

#[tokio::test]
async fn a_duplicate_terminal_notification_does_not_rewrite_metadata() {
    let metadata = Arc::new(RecordingMetadata::default());
    let layer = ResultLayer::new(
        Arc::new(DispatchGate::new(GateSettings::from_pairs(&[]))),
        metadata.clone(),
    );
    let plan = plan("agent-1", "parent-1");
    layer.register(plan.clone()).await.expect("a record");
    let location = SubagentMetadataLocation {
        parent_session_id: SessionId::from("parent-1"),
        agent_id: AgentId::from("agent-1"),
    };
    metadata.insert(
        &location,
        SubagentMetadata {
            parent_session_id: Some(SessionId::from("parent-1")),
            start_time: Some(Utc::now()),
            ..SubagentMetadata::default()
        },
    );

    layer
        .notify_terminal(&plan.agent_id, SubagentStatus::Completed, None)
        .await
        .expect("the first terminal state is stored");
    let first = metadata.get(&location).expect("the metadata exists");
    // 第二次通知被台账拒绝（首终态生效），元数据保持第一次收场的结果。
    layer
        .notify_terminal(&plan.agent_id, SubagentStatus::Failed, None)
        .await
        .expect("a duplicate terminal notification is ignored");
    let second = metadata.get(&location).expect("the metadata exists");
    assert_eq!(second.status, Some(SubagentStatus::Completed));
    assert_eq!(second.end_time, first.end_time);
}

#[tokio::test]
async fn silent_records_keep_only_the_latest_twenty_per_parent() {
    let layer = layer();
    for index in 0..21 {
        let mut plan = plan(&format!("agent-{index}"), "parent");
        plan.form = SubagentForm::SilentFork;
        layer
            .register(plan.clone())
            .await
            .expect("the ledger accepts a silent plan");
        layer
            .notify_terminal(&plan.agent_id, SubagentStatus::Completed, Some("done"))
            .await
            .expect("the silent record is settled in memory");
    }

    // 最旧的一条被淘汰，最新的二十条仍在内存里。
    assert!(matches!(
        layer.record(&parent(), &AgentId::from("agent-0")).await,
        Err(AgentCoordinationError::AgentNotFound { .. })
    ));
    for index in 1..21 {
        let record = layer
            .record(&parent(), &AgentId::from(format!("agent-{index}").as_str()))
            .await
            .expect("the latest twenty survive");
        assert_eq!(record.status, SubagentStatus::Completed);
    }

    // 列表视图看不到静默记录，即使它们还能按标识查回来。
    assert!(
        layer.list(&parent()).await.expect("a list").is_empty(),
        "silent records are filtered out of the list"
    );
}
