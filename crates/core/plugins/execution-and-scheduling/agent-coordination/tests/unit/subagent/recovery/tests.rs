//! `RecoveryLayer` 的行为：候选筛选、拒绝清单与续命前的前置校验。
//!
//! 恢复层要两条上游服务（代理运行时、会话），这里直接引入 `tests/support` 的内存替身：
//! 单元测试与集成测试因此共用同一套替身，`src/` 内不放测试辅助文件。入口见
//! `src/subagent/recovery.rs` 里的 `#[cfg(test)]` + `#[path]`。
//!
//! 候选筛选的用例只依赖台账：失败类型是否在已知集合内、同父会话是否已有更晚的成功终态，
//! 都是纯进程内状态，因此不必脚本化上游。

#[path = "../../../support/fake_services.rs"]
#[allow(dead_code)]
mod fake_services;

use agent_coordination_contracts::ports::{TaskId, TaskRuntimePort, TaskTerminalStatus};
use agent_coordination_contracts::subagent::{
    CallerContext, DispatchInput, RecoveryCandidateErrorType, RecoveryCandidateStatus,
    SubagentForm, SubagentStatus,
};
use agent_runtime_contracts::execution_and_scheduling::AgentPresenter;

use chrono::{DateTime, Utc};

use super::*;
use crate::config::GateSettings;
use crate::subagent::types::{DispatchPlan, DispatchRecord};
use fake_services::{
    DiskFileStore, FakeAgentRuntime, FakeMetadataStore, FakeSession, FakeTaskRuntime,
    FakeWorkspace, agent_runtime_service, session_service,
};

/// 一次恢复测试用的装配：层本身加上两个可断言的替身句柄。
struct Rig {
    /// 被驱动的恢复层；台账在这里面。
    layer: RecoveryLayer,
    /// 运行时替身：记录提交、脚本化终态。
    runtime: FakeAgentRuntime,
    /// 会话替身：记录被打开的会话。
    session: FakeSession,
}

/// 装配一个只有默认替身脚本的恢复层。
fn rig() -> Rig {
    let runtime = FakeAgentRuntime::new();
    let session = FakeSession::new();
    let gate = Arc::new(DispatchGate::new(GateSettings::from_pairs(&[])));
    let layer = RecoveryLayer::new(
        gate,
        Arc::new(agent_runtime_service(runtime.clone())),
        Arc::new(session_service(session.clone())),
        Arc::new(FakeMetadataStore::new()),
        // 不注入跟踪端口：用例只关心占位与结算语义，不装配任务链路。
        None,
    );
    Rig {
        layer,
        runtime,
        session,
    }
}

/// 一个装配了唤醒跟踪端口的恢复层夹具：任务端口、进度表、在途 activation 表与工作副本
/// 全部接线，投递与续命因此走生产同款的登记、跟踪、结算链路。
struct TrackedRig {
    /// 被驱动的恢复层。
    layer: RecoveryLayer,
    /// 运行时替身：记录提交、脚本化终态。
    runtime: FakeAgentRuntime,
    /// 任务端口替身：记录登记与结算。
    tasks: FakeTaskRuntime,
    /// 在途 activation 表：收场后 `drain` 等监控任务结束。
    activations: Arc<Activations>,
}

/// 装配一个带唤醒跟踪端口的恢复层。
fn tracked_rig() -> TrackedRig {
    let runtime = FakeAgentRuntime::new();
    let tasks = FakeTaskRuntime::available();
    let task_runtime: Arc<dyn TaskRuntimePort> = Arc::new(tasks.clone());
    let progress = Arc::new(SubagentProgress::new(Arc::clone(&task_runtime)));
    let workspace: Arc<dyn SubagentWorkspacePort> = Arc::new(FakeWorkspace::available());
    let activations = Arc::new(Activations::new(core_contracts::CancellationToken::new()));
    let gate = Arc::new(DispatchGate::new(GateSettings::from_pairs(&[])));
    let layer = RecoveryLayer::new(
        gate,
        Arc::new(agent_runtime_service(runtime.clone())),
        Arc::new(session_service(FakeSession::new())),
        Arc::new(FakeMetadataStore::new()),
        Some(DeliverTracking {
            activations: activations.clone(),
            task_runtime,
            progress,
            workspace,
        }),
    );
    TrackedRig {
        layer,
        runtime,
        tasks,
        activations,
    }
}

/// 构造一条最小可用的派发计划：标识与父会话由参数给出。
fn plan(agent_id: &str, parent_session: &str) -> DispatchPlan {
    plan_with_form(agent_id, parent_session, SubagentForm::Sync)
}

/// 按执行形态构造派发计划：后台形态的记录是唤醒轮次最常见的既有形状。
fn plan_with_form(agent_id: &str, parent_session: &str, form: SubagentForm) -> DispatchPlan {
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
        form,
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

/// 往台账里写一条记录；时间戳由调用方给出，用例得以构造“更晚的成功”。
fn insert(
    layer: &RecoveryLayer,
    agent_id: &str,
    parent_session: &str,
    status: SubagentStatus,
    error_type: Option<&str>,
    summary: Option<&str>,
    terminal_at: Option<DateTime<Utc>>,
) {
    insert_with_form(
        layer,
        agent_id,
        parent_session,
        SubagentForm::Sync,
        None,
        status,
        error_type,
        summary,
        terminal_at,
    );
}

/// 往台账里写一条后台形态、带任务编号的终态记录：SendMessage 唤醒的典型既有形状。
fn insert_background(
    layer: &RecoveryLayer,
    agent_id: &str,
    parent_session: &str,
    status: SubagentStatus,
    summary: Option<&str>,
    terminal_at: Option<DateTime<Utc>>,
) {
    insert_with_form(
        layer,
        agent_id,
        parent_session,
        SubagentForm::Background,
        Some(TaskId::new(agent_id)),
        status,
        None,
        summary,
        terminal_at,
    );
}

/// 按执行形态与任务编号写一条记录的公共入口。
#[allow(clippy::too_many_arguments)]
fn insert_with_form(
    layer: &RecoveryLayer,
    agent_id: &str,
    parent_session: &str,
    form: SubagentForm,
    task_id: Option<TaskId>,
    status: SubagentStatus,
    error_type: Option<&str>,
    summary: Option<&str>,
    terminal_at: Option<DateTime<Utc>>,
) {
    let plan = plan_with_form(agent_id, parent_session, form);
    let created_at = Utc::now();
    let parent_session = plan.parent_session_id.clone();
    layer.gate.upsert_record(
        &parent_session,
        DispatchRecord {
            plan,
            status,
            terminating: false,
            submission_id: None,
            task_id,
            summary: summary.map(str::to_owned),
            error_type: error_type.map(str::to_owned),
            created_at,
            updated_at: created_at,
            terminal_at,
        },
    );
}

#[tokio::test]
async fn a_crashed_record_is_a_process_crashed_candidate_and_resumes_in_a_new_generation() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    // 台账落在父会话的会话数据目录下：替身会话把根指向临时目录，目录形状与真实宿主一致。
    let session_root = dir.path().to_path_buf();
    let ledger_session = FakeSession::with_data_root(session_root.clone());
    let ledger = Arc::new(LedgerStoreLayer::new(
        Arc::new(fs_contracts::FileSystemService::new(DiskFileStore::new())),
        Arc::new(session_service(ledger_session)),
        core_contracts::CancellationToken::new(),
    ));

    // 代次 A：登记并落盘一条 Pending，然后“崩溃”——不再给它任何终态写入。
    let metadata: Arc<dyn SubagentMetadataStore> = Arc::new(FakeMetadataStore::new());
    let gate_a = Arc::new(DispatchGate::new(GateSettings::from_pairs(&[])));
    let results_a = ResultLayer::with_ledger(gate_a, ledger.clone(), Arc::clone(&metadata));
    let plan = plan("agent-1", "parent");
    results_a.register(plan.clone()).await.expect("registered");
    results_a.persist_dispatch(plan).await;

    // 代次 B：新的门控、同一个会话数据目录；内存为空，不预热。
    let runtime = FakeAgentRuntime::new();
    let session = FakeSession::with_data_root(session_root);
    let gate_b = Arc::new(DispatchGate::new(GateSettings::from_pairs(&[])));
    let layer = RecoveryLayer::with_ledger(
        gate_b.clone(),
        ledger,
        Arc::new(agent_runtime_service(runtime)),
        Arc::new(session_service(session)),
        metadata,
        None,
    );

    let parent = SessionId::from("parent");
    let candidates = layer
        .candidates(&parent)
        .await
        .expect("the candidates are readable");
    assert_eq!(candidates.len(), 1);
    assert_eq!(
        candidates[0].error_type,
        RecoveryCandidateErrorType::ProcessCrashed
    );
    assert_eq!(
        candidates[0].status,
        RecoveryCandidateStatus::RecommendedRetry
    );

    let resumed = layer
        .resume_stopped(&parent, &AgentId::from("agent-1"), "continue")
        .await
        .expect("the interrupted agent resumes");
    assert_eq!(resumed.status, SubagentStatus::Completed);

    // 终态写盘后记录离开内存；查询回读磁盘仍然一致。
    assert!(
        gate_b.record(&AgentId::from("agent-1")).is_none(),
        "a terminal record does not stay in the in-memory ledger"
    );
    let result = layer
        .results()
        .get_result(&parent, &AgentId::from("agent-1"))
        .await
        .expect("the result is read back from the ledger file");
    assert_eq!(result.status, SubagentStatus::Completed);
}

#[tokio::test]
async fn a_repeated_terminal_notification_never_rewrites_the_settled_record() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let session = FakeSession::with_data_root(dir.path().to_path_buf());
    let ledger = Arc::new(LedgerStoreLayer::new(
        Arc::new(fs_contracts::FileSystemService::new(DiskFileStore::new())),
        Arc::new(session_service(session)),
        core_contracts::CancellationToken::new(),
    ));
    let gate = Arc::new(DispatchGate::new(GateSettings::from_pairs(&[])));
    let metadata: Arc<dyn SubagentMetadataStore> = Arc::new(FakeMetadataStore::new());
    let results = ResultLayer::with_ledger(gate.clone(), ledger.clone(), Arc::clone(&metadata));
    let plan = plan("agent-1", "parent");
    results.register(plan.clone()).await.expect("registered");
    results.persist_dispatch(plan).await;

    let agent_id = AgentId::from("agent-1");
    results
        .notify_terminal(&agent_id, SubagentStatus::Failed, Some("first"))
        .await
        .expect("the first settlement succeeds");

    // 第二次通知已经没有活记录可写：收场类入口只认内存里的活记录，不会回读盘上那份已经成立的
    // 终态再“假装忽略一次”。调用方照惯例只记 WARN，不改写任何状态。
    let error = results
        .notify_terminal(&agent_id, SubagentStatus::Completed, Some("second"))
        .await
        .expect_err("a settled record has already left the in-memory ledger");
    assert_eq!(error.code(), "agent_not_found");

    // 盘上只有一个终态：第二次通知没有覆盖第一次的结果。
    let stored = ledger
        .read(&SessionId::from("parent"), &agent_id)
        .await
        .expect("the ledger is readable")
        .expect("the record exists");
    assert_eq!(stored.status, SubagentStatus::Failed);
    assert_eq!(stored.summary.as_deref(), Some("first"));
    assert!(stored.terminal_at.is_some());
    assert!(gate.record(&agent_id).is_none());
}

#[tokio::test]
async fn a_record_that_is_still_live_in_this_process_is_not_a_crashed_candidate() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    // 台账落在父会话的会话数据目录下，与上面那条用例保持同一套替身形状。
    let session = FakeSession::with_data_root(dir.path().to_path_buf());
    let ledger = Arc::new(LedgerStoreLayer::new(
        Arc::new(fs_contracts::FileSystemService::new(DiskFileStore::new())),
        Arc::new(session_service(session)),
        core_contracts::CancellationToken::new(),
    ));
    let gate = Arc::new(DispatchGate::new(GateSettings::from_pairs(&[])));
    let metadata: Arc<dyn SubagentMetadataStore> = Arc::new(FakeMetadataStore::new());
    let results = ResultLayer::with_ledger(
        Arc::clone(&gate),
        Arc::clone(&ledger),
        Arc::clone(&metadata),
    );
    let layer = RecoveryLayer::with_ledger(
        Arc::clone(&gate),
        ledger,
        Arc::new(agent_runtime_service(FakeAgentRuntime::new())),
        Arc::new(session_service(FakeSession::new())),
        metadata,
        None,
    );

    // 派发已落盘、运行已受理：盘上与内存里都是 `Running`，也就是“这次运行还在跑”。
    let plan = plan("agent-1", "parent");
    let agent_id = plan.agent_id.clone();
    results.register(plan.clone()).await.expect("registered");
    results.persist_dispatch(plan).await;
    results
        .attach_task(&agent_id, TaskId::new("task-1"))
        .await
        .expect("the run is accepted");

    // 内存里还有记录，说明这条 `Running` 属于本进程：它没有崩溃，不能做重启投影，
    // 否则刚续命、还在跑的子代理会立刻以 `process_crashed` 再次出现在待恢复列表里。
    assert_eq!(
        gate.record(&agent_id).expect("a live record").status,
        SubagentStatus::Running
    );
    let candidates = layer
        .candidates(&SessionId::from("parent"))
        .await
        .expect("a candidate list");
    assert!(
        candidates.is_empty(),
        "a subagent that is still running in this process is not a recovery candidate"
    );
}

#[tokio::test]
async fn resuming_a_record_filed_under_another_parent_session_reports_the_missing_record() {
    let rig = rig();
    // 记录属于另一个父会话：同一子代理标识在别的父会话下不构成这条续命的对象。
    insert(
        &rig.layer,
        "agent-1",
        "other",
        SubagentStatus::Failed,
        Some("rate_limit"),
        None,
        Some(Utc::now()),
    );

    let error = rig
        .layer
        .resume_stopped(
            &SessionId::from("parent"),
            &AgentId::from("agent-1"),
            "continue",
        )
        .await
        .expect_err("a record filed under another parent session cannot be resumed from here");
    assert_eq!(error.code(), "session_record_missing");

    // 没有碰任何上游：越界的续命不应打开会话，也不该提交运行。
    assert!(rig.session.opened_sessions().is_empty());
    assert!(rig.runtime.requests().is_empty());

    // 另一父会话下的记录保持原状：没有被重新打开成 `Running`，也没有被占位。
    let untouched = rig
        .layer
        .gate
        .record(&AgentId::from("agent-1"))
        .expect("a record");
    assert_eq!(untouched.status, SubagentStatus::Failed);
    assert!(!untouched.terminating);
    assert!(untouched.terminal_at.is_some());
}

#[tokio::test]
async fn resuming_an_unknown_agent_reports_the_missing_record() {
    let rig = rig();

    let error = rig
        .layer
        .resume_stopped(
            &SessionId::from("parent"),
            &AgentId::from("gone"),
            "continue",
        )
        .await
        .expect_err("no record means nothing to resume");
    assert_eq!(error.to_string(), "the dispatch record of gone is gone");
    assert_eq!(error.code(), "session_record_missing");

    // 没有记录就不该碰任何上游：既不打开会话，也不提交运行。
    assert!(rig.session.opened_sessions().is_empty());
    assert!(rig.runtime.requests().is_empty());
}

#[tokio::test]
async fn resuming_a_running_record_is_an_internal_error() {
    let rig = rig();
    insert(
        &rig.layer,
        "agent-1",
        "parent",
        SubagentStatus::Running,
        None,
        None,
        None,
    );

    let error = rig
        .layer
        .resume_stopped(
            &SessionId::from("parent"),
            &AgentId::from("agent-1"),
            "continue",
        )
        .await
        .expect_err("only failed or terminated agents may be resumed");
    assert_eq!(error.code(), "internal");
    assert!(rig.runtime.requests().is_empty());
}

#[tokio::test]
async fn only_failed_records_with_a_known_error_type_are_candidates() {
    let rig = rig();
    let parent = SessionId::from("parent");
    let terminal = Some(Utc::now());
    insert(
        &rig.layer,
        "failed-rate-limit",
        "parent",
        SubagentStatus::Failed,
        Some("rate_limit"),
        Some("429 too many requests"),
        terminal,
    );
    insert(
        &rig.layer,
        "failed-api-error",
        "parent",
        SubagentStatus::Failed,
        Some("api_error"),
        Some("upstream timeout"),
        terminal,
    );
    insert(
        &rig.layer,
        "failed-no-response",
        "parent",
        SubagentStatus::Failed,
        Some("no_response_requested"),
        None,
        terminal,
    );
    // 以下四条都不该成为候选：未知失败类型、非失败状态、没有失败类型。
    insert(
        &rig.layer,
        "failed-unknown-type",
        "parent",
        SubagentStatus::Failed,
        Some("disk_full"),
        Some("?"),
        terminal,
    );
    insert(
        &rig.layer,
        "completed",
        "parent",
        SubagentStatus::Completed,
        None,
        Some("ok"),
        terminal,
    );
    insert(
        &rig.layer,
        "terminated",
        "parent",
        SubagentStatus::Terminated,
        None,
        None,
        terminal,
    );
    insert(
        &rig.layer,
        "failed-without-type",
        "parent",
        SubagentStatus::Failed,
        None,
        Some("boom"),
        terminal,
    );

    let candidates = rig
        .layer
        .candidates(&parent)
        .await
        .expect("a candidate list");
    let mut ids: Vec<AgentId> = candidates
        .iter()
        .map(|candidate| candidate.agent_id.clone())
        .collect();
    ids.sort();

    assert_eq!(
        ids,
        vec![
            AgentId::from("failed-api-error"),
            AgentId::from("failed-no-response"),
            AgentId::from("failed-rate-limit"),
        ]
    );
    let rate_limited = candidates
        .iter()
        .find(|candidate| candidate.agent_id == AgentId::from("failed-rate-limit"))
        .expect("the rate limited agent is a candidate");
    assert_eq!(
        rate_limited.error_type,
        RecoveryCandidateErrorType::RateLimit
    );
    assert_eq!(
        rate_limited.status,
        RecoveryCandidateStatus::RecommendedRetry
    );
    assert_eq!(rate_limited.summary, "429 too many requests");
}

#[tokio::test]
async fn a_failure_without_a_summary_reads_as_no_output() {
    let rig = rig();
    insert(
        &rig.layer,
        "failed",
        "parent",
        SubagentStatus::Failed,
        Some("rate_limit"),
        None,
        Some(Utc::now()),
    );

    let candidates = rig
        .layer
        .candidates(&SessionId::from("parent"))
        .await
        .expect("a candidate list");
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].summary, "no output");
}

#[tokio::test]
async fn completions_do_not_change_the_recommendation_grade() {
    let rig = rig();
    let base = Utc::now();
    // 早失败、晚成功：恢复永远由调用方选择，不再按“后续有没有成功”降级。
    insert(
        &rig.layer,
        "failed-before-success",
        "parent",
        SubagentStatus::Failed,
        Some("rate_limit"),
        Some("first attempt"),
        Some(base),
    );
    insert(
        &rig.layer,
        "completed-later",
        "parent",
        SubagentStatus::Completed,
        None,
        Some("ok"),
        Some(base + chrono::Duration::seconds(10)),
    );
    insert(
        &rig.layer,
        "failed-after-success",
        "parent",
        SubagentStatus::Failed,
        Some("rate_limit"),
        Some("second attempt"),
        Some(base + chrono::Duration::seconds(20)),
    );

    let candidates = rig
        .layer
        .candidates(&SessionId::from("parent"))
        .await
        .expect("a candidate list");
    for agent_id in ["failed-before-success", "failed-after-success"] {
        let candidate = candidates
            .iter()
            .find(|candidate| candidate.agent_id == AgentId::from(agent_id))
            .expect("both failures are candidates");
        assert_eq!(
            candidate.status,
            RecoveryCandidateStatus::RecommendedRetry,
            "{agent_id} is a candidate regardless of later completions"
        );
    }
}

#[tokio::test]
async fn candidates_only_come_from_the_asked_parent_session() {
    let rig = rig();
    insert(
        &rig.layer,
        "failed-here",
        "parent",
        SubagentStatus::Failed,
        Some("rate_limit"),
        None,
        Some(Utc::now()),
    );
    insert(
        &rig.layer,
        "failed-elsewhere",
        "other",
        SubagentStatus::Failed,
        Some("rate_limit"),
        None,
        Some(Utc::now()),
    );

    let candidates = rig
        .layer
        .candidates(&SessionId::from("parent"))
        .await
        .expect("a candidate list");
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].agent_id, AgentId::from("failed-here"));
}

#[tokio::test]
async fn ids_that_are_not_candidates_are_rejected_not_ignored() {
    let rig = rig();
    insert(
        &rig.layer,
        "failed-unknown-type",
        "parent",
        SubagentStatus::Failed,
        Some("disk_full"),
        None,
        Some(Utc::now()),
    );

    let result = rig
        .layer
        .batch_recover(
            &SessionId::from("parent"),
            &[
                AgentId::from("ghost"),
                AgentId::from("failed-unknown-type"),
                AgentId::from("completed"),
            ],
        )
        .await
        .expect("an all-rejected batch is not an error");

    assert_eq!(
        result.rejected_agent_ids,
        vec![
            AgentId::from("ghost"),
            AgentId::from("failed-unknown-type"),
            AgentId::from("completed"),
        ],
        "every unaccepted id is reported back, in request order"
    );
    assert!(result.attempts.is_empty());
}

#[tokio::test]
async fn a_failed_resume_is_recorded_as_an_attempt_failure() {
    let rig = rig();
    insert(
        &rig.layer,
        "agent-1",
        "parent",
        SubagentStatus::Failed,
        Some("rate_limit"),
        None,
        Some(Utc::now()),
    );
    rig.runtime
        .fail_run(agent_runtime_contracts::execution_and_scheduling::AgentError::NotFound);

    let result = rig
        .layer
        .batch_recover(&SessionId::from("parent"), &[AgentId::from("agent-1")])
        .await
        .expect("a single failure does not abort the batch");

    assert!(result.rejected_agent_ids.is_empty());
    assert_eq!(result.attempts.len(), 1);
    assert!(!result.attempts[0].success);
    assert_eq!(result.attempts[0].error.as_deref(), Some("runtime"));

    // 失败必须把记录结算回终态：留在 `Running` 上的记录会让这个子代理永远“看起来在跑”。
    let settled = rig
        .layer
        .gate
        .record(&AgentId::from("agent-1"))
        .expect("a record");
    assert_eq!(settled.status, SubagentStatus::Failed);
    assert_eq!(settled.error_type.as_deref(), Some("start_failed"));
    assert!(settled.terminal_at.is_some());
}

/// 插入一条失败记录并返回被续命的标识，供逐条分类用例复用。
fn failed_record(layer: &RecoveryLayer) -> AgentId {
    insert(
        layer,
        "agent-1",
        "parent",
        SubagentStatus::Failed,
        Some("rate_limit"),
        None,
        Some(Utc::now()),
    );
    AgentId::from("agent-1")
}

#[tokio::test]
async fn a_missing_child_session_is_reported_as_a_missing_record() {
    let rig = rig();
    let agent_id = failed_record(&rig.layer);
    rig.session.script_open_not_found();

    let error = rig
        .layer
        .resume_stopped(&SessionId::from("parent"), &agent_id, "continue")
        .await
        .expect_err("a deleted child session cannot be resumed");
    assert_eq!(error.code(), "session_record_missing");
    assert!(
        rig.runtime.requests().is_empty(),
        "nothing is submitted when the session is gone"
    );

    // 记录结算回终态，分类说明“这次没有开始”。
    let settled = rig.layer.gate.record(&agent_id).expect("a record");
    assert_eq!(settled.status, SubagentStatus::Failed);
    assert_eq!(settled.error_type.as_deref(), Some("start_failed"));
}

#[tokio::test]
async fn a_cancelled_resume_reports_terminated_and_is_classified() {
    let rig = rig();
    let agent_id = failed_record(&rig.layer);
    rig.runtime.script_cancelled_before_start();

    let resumed = rig
        .layer
        .resume_stopped(&SessionId::from("parent"), &agent_id, "continue")
        .await
        .expect("a cancelled run is still a settled resume");

    assert_eq!(resumed.status, SubagentStatus::Terminated);
    let record = rig.layer.gate.record(&agent_id).expect("a record");
    assert_eq!(record.status, SubagentStatus::Terminated);
    assert_eq!(record.error_type.as_deref(), Some("cancelled"));
    assert!(record.terminal_at.is_some());
}

#[tokio::test]
async fn a_run_that_never_started_is_classified_as_start_failed() {
    let rig = rig();
    let agent_id = failed_record(&rig.layer);
    rig.runtime.script_not_processed(
        agent_runtime_contracts::execution_and_scheduling::NotProcessedReason::StartFailed,
    );

    let resumed = rig
        .layer
        .resume_stopped(&SessionId::from("parent"), &agent_id, "continue")
        .await
        .expect("a run that failed to start is still a settled resume");

    assert_eq!(resumed.status, SubagentStatus::Failed);
    let record = rig.layer.gate.record(&agent_id).expect("a record");
    assert_eq!(record.status, SubagentStatus::Failed);
    assert_eq!(record.error_type.as_deref(), Some("start_failed"));
}

#[tokio::test]
async fn a_closing_runtime_is_classified_and_reported_as_terminated() {
    let rig = rig();
    let agent_id = failed_record(&rig.layer);
    rig.runtime.script_not_processed(
        agent_runtime_contracts::execution_and_scheduling::NotProcessedReason::Closing,
    );

    let resumed = rig
        .layer
        .resume_stopped(&SessionId::from("parent"), &agent_id, "continue")
        .await
        .expect("a closing runtime is still a settled resume");

    assert_eq!(resumed.status, SubagentStatus::Terminated);
    let record = rig.layer.gate.record(&agent_id).expect("a record");
    assert_eq!(record.status, SubagentStatus::Terminated);
    assert_eq!(record.error_type.as_deref(), Some("closing"));
}

#[tokio::test]
async fn a_completed_resume_clears_the_old_failure_type() {
    let rig = rig();
    let agent_id = failed_record(&rig.layer);

    let resumed = rig
        .layer
        .resume_stopped(&SessionId::from("parent"), &agent_id, "continue")
        .await
        .expect("the resumed run completes");

    // 返回值就是台账里的终态；成功收场后旧失败分类必须消失。
    assert_eq!(resumed.status, SubagentStatus::Completed);
    assert_eq!(resumed.submission_id, "submission-0");
    let record = rig.layer.gate.record(&agent_id).expect("a record");
    assert_eq!(record.status, SubagentStatus::Completed);
    assert_eq!(record.summary.as_deref(), Some("done"));
    assert!(record.error_type.is_none());
    assert!(record.terminal_at.is_some());
}

#[tokio::test]
async fn a_resumed_run_that_fails_is_classified_as_run_failed() {
    let rig = rig();
    let agent_id = failed_record(&rig.layer);
    rig.runtime.script_run_outcome(
        agent_runtime_contracts::execution_and_scheduling::LoopOutcome::Failed,
        None,
        Vec::new(),
        fake_services::default_usage(),
    );

    let resumed = rig
        .layer
        .resume_stopped(&SessionId::from("parent"), &agent_id, "continue")
        .await
        .expect("a failed run is still a settled resume");

    assert_eq!(resumed.status, SubagentStatus::Failed);
    let record = rig.layer.gate.record(&agent_id).expect("a record");
    assert_eq!(record.status, SubagentStatus::Failed);
    assert_eq!(record.error_type.as_deref(), Some("run_failed"));
    assert!(record.summary.is_none());
}

#[tokio::test]
async fn a_settled_resume_is_no_longer_a_recovery_candidate() {
    let rig = rig();
    let agent_id = failed_record(&rig.layer);
    rig.runtime
        .fail_run(agent_runtime_contracts::execution_and_scheduling::AgentError::NotFound);
    rig.layer
        .resume_stopped(&SessionId::from("parent"), &agent_id, "continue")
        .await
        .expect_err("the resume fails at submission");

    // 续命自己写入的失败分类不构成候选：同一条路径再自动重试一次没有意义。
    let candidates = rig
        .layer
        .candidates(&SessionId::from("parent"))
        .await
        .expect("a candidate list");
    assert!(
        candidates.is_empty(),
        "a resume-induced failure is not auto-retried"
    );
}

#[tokio::test]
async fn a_completed_record_can_be_continued_by_a_delivery() {
    let rig = rig();
    insert(
        &rig.layer,
        "agent-1",
        "parent",
        SubagentStatus::Completed,
        None,
        Some("done"),
        Some(Utc::now()),
    );

    let delivered = rig
        .layer
        .deliver(
            &SessionId::from("parent"),
            &AgentId::from("agent-1"),
            "one more pass",
        )
        .await
        .expect("a finished subagent accepts another round");

    assert_eq!(delivered.status, SubagentStatus::Running);
    assert!(!delivered.queued, "a finished record starts a new round");
    assert!(!delivered.submission_id.is_empty());
    // 投递只看受理：它不等待这一轮的终态，因此后台监控台账仍是唯一的结算方。
    assert_eq!(
        rig.runtime.wait_calls(),
        0,
        "delivery never waits for the run"
    );
    let record = rig
        .layer
        .gate
        .record(&AgentId::from("agent-1"))
        .expect("a record");
    assert_eq!(record.status, SubagentStatus::Running);
    assert!(
        record.terminal_at.is_none(),
        "a new round clears the terminal time"
    );
}

#[tokio::test]
async fn delivering_to_a_pending_record_is_refused() {
    let rig = rig();
    insert(
        &rig.layer,
        "agent-1",
        "parent",
        SubagentStatus::Pending,
        None,
        None,
        None,
    );

    let error = rig
        .layer
        .deliver(
            &SessionId::from("parent"),
            &AgentId::from("agent-1"),
            "hello",
        )
        .await
        .expect_err("a pending record has no run to queue onto");
    assert_eq!(error.code(), "internal");
    assert!(rig.runtime.requests().is_empty());
    assert!(rig.session.opened_sessions().is_empty());
}

#[tokio::test]
async fn resuming_a_completed_record_starts_a_new_round() {
    let rig = rig();
    insert(
        &rig.layer,
        "agent-1",
        "parent",
        SubagentStatus::Completed,
        None,
        Some("done"),
        Some(Utc::now()),
    );

    let resumed = rig
        .layer
        .resume_stopped(
            &SessionId::from("parent"),
            &AgentId::from("agent-1"),
            "continue",
        )
        .await
        .expect("a completed record is a settled record");
    assert_eq!(resumed.status, SubagentStatus::Completed);
    assert_eq!(
        rig.runtime.requests().len(),
        1,
        "the resume submits one run"
    );
}

/// 投递受理后，唤醒轮次进入与首轮后台派发同一条链路：任务以子代理标识登记，在途
/// activation 表的监控任务在收场时把台账结算成终态、把新摘要结算进任务端口——父级用
/// `TaskOutput` 读到的因此是本轮的新值，而不是上一轮的旧值。
#[tokio::test]
async fn a_delivered_round_is_registered_tracked_and_settled() {
    let rig = tracked_rig();
    insert_background(
        &rig.layer,
        "agent-1",
        "parent",
        SubagentStatus::Completed,
        Some("READY"),
        Some(Utc::now()),
    );
    rig.runtime.script_completed("收到");

    let delivered = rig
        .layer
        .deliver(
            &SessionId::from("parent"),
            &AgentId::from("agent-1"),
            "one more pass",
        )
        .await
        .expect("a finished subagent accepts another round");
    assert_eq!(delivered.status, SubagentStatus::Running);
    assert!(!delivered.queued);

    // 任务已按子代理标识按后台形态登记：TaskOutput 的键因此不变。
    let registrations = rig.tasks.registrations();
    assert_eq!(registrations.len(), 1);
    assert_eq!(
        registrations[0].task_id.as_ref().map(|id| id.as_str()),
        Some("agent-1")
    );
    assert!(!registrations[0].foreground);

    // 等监控任务收场：脚本化的报告立即返回，drain join 全部监控。
    rig.activations.drain().await;

    // 台账按运行报告收场：新摘要是本轮回复，不再悬在 Running 上。
    let result = rig
        .layer
        .results()
        .get_result(&SessionId::from("parent"), &AgentId::from("agent-1"))
        .await
        .expect("the settled result is readable");
    assert_eq!(result.status, SubagentStatus::Completed);
    assert_eq!(result.summary.as_deref(), Some("收到"));

    // 任务端口按同一报告结算：状态与新摘要都属于这一轮。
    let finishes = rig.tasks.finishes();
    assert_eq!(finishes.len(), 1);
    assert_eq!(finishes[0].0.task_id.as_str(), "agent-1");
    assert_eq!(finishes[0].1.status, TaskTerminalStatus::Completed);
    assert_eq!(finishes[0].1.summary.as_deref(), Some("收到"));
}

/// 上一轮“台账已终态、任务结算在途”的微窗口里登记会被拒一次：投递重试吸收它，不把一次
/// 正常的唤醒报成失败。
#[tokio::test]
async fn a_delivered_round_retries_the_task_registration_window() {
    let rig = tracked_rig();
    insert_background(
        &rig.layer,
        "agent-1",
        "parent",
        SubagentStatus::Completed,
        Some("READY"),
        Some(Utc::now()),
    );
    rig.runtime.script_completed("收到");
    // 首次登记按“同 id 在册未终态”拒绝一次（一次性脚本），之后照常。
    rig.tasks.script_register_conflict_next();

    let delivered = rig
        .layer
        .deliver(
            &SessionId::from("parent"),
            &AgentId::from("agent-1"),
            "one more pass",
        )
        .await
        .expect("the transient registration conflict is retried");
    assert_eq!(delivered.status, SubagentStatus::Running);
    assert!(rig.tasks.register_attempts() >= 2);

    rig.activations.drain().await;
    let result = rig
        .layer
        .results()
        .get_result(&SessionId::from("parent"), &AgentId::from("agent-1"))
        .await
        .expect("the settled result is readable");
    assert_eq!(result.status, SubagentStatus::Completed);
    assert_eq!(result.summary.as_deref(), Some("收到"));
}

/// 同步形态的记录被唤醒时同样按后台任务登记：它此前没有可查询的任务视图，唤醒轮次因此
/// 获得输出文件与完成通知的同等待遇。
#[tokio::test]
async fn a_sync_record_woken_up_registers_a_background_task() {
    let rig = tracked_rig();
    insert(
        &rig.layer,
        "agent-1",
        "parent",
        SubagentStatus::Completed,
        None,
        Some("done"),
        Some(Utc::now()),
    );
    rig.runtime.script_completed("收到");

    rig.layer
        .deliver(
            &SessionId::from("parent"),
            &AgentId::from("agent-1"),
            "one more pass",
        )
        .await
        .expect("a finished sync subagent accepts another round");

    let registrations = rig.tasks.registrations();
    assert_eq!(registrations.len(), 1);
    assert!(
        !registrations[0].foreground,
        "the wake-up round is background"
    );
    assert_eq!(
        registrations[0].task_id.as_ref().map(|id| id.as_str()),
        Some("agent-1")
    );

    rig.activations.drain().await;
    let record = rig
        .layer
        .gate
        .record(&AgentId::from("agent-1"))
        .expect("a record");
    assert_eq!(record.status, SubagentStatus::Completed);
    assert_eq!(record.summary.as_deref(), Some("收到"));
    // 同步形态的记录由此获得任务编号：终止链路可按它请求 stop。
    assert_eq!(
        record.task_id.as_ref().map(|id| id.as_str()),
        Some("agent-1")
    );
}

/// 续命同样走任务链路：等待终态后，同一个结算入口同时写台账与任务端口。
#[tokio::test]
async fn a_resumed_round_settles_the_task_side_too() {
    let rig = tracked_rig();
    insert_background(
        &rig.layer,
        "agent-1",
        "parent",
        SubagentStatus::Failed,
        None,
        Some(Utc::now()),
    );
    rig.layer
        .gate
        .update_record(&AgentId::from("agent-1"), |record| {
            record.error_type = Some("rate_limit".to_owned());
        });
    rig.runtime.script_completed("收到");

    let resumed = rig
        .layer
        .resume_stopped(
            &SessionId::from("parent"),
            &AgentId::from("agent-1"),
            "continue the review",
        )
        .await
        .expect("the stopped agent is resumed");
    assert_eq!(resumed.status, SubagentStatus::Completed);

    let finishes = rig.tasks.finishes();
    assert_eq!(finishes.len(), 1);
    assert_eq!(finishes[0].0.task_id.as_str(), "agent-1");
    assert_eq!(finishes[0].1.status, TaskTerminalStatus::Completed);
    assert_eq!(finishes[0].1.summary.as_deref(), Some("收到"));
}
