//! `Activations` 的行为：报告决定终态、等待错误按失败只结算一次、代次退出取消并 join。
//!
//! 台账只读上游的两个事实源：运行时交付的提交报告，以及任务端口的结算记录。因此这些用例
//! 直接引入 `tests/support` 的内存替身（单元测试与集成测试共用同一套替身，`src/` 内不放测试
//! 辅助文件），断言落在"替身记录了什么"与"派发记录变成了什么"上。入口见
//! `src/subagent/execution/activation.rs` 里的 `#[cfg(test)]` + `#[path]`。

// 与恢复层的单元测试共用同一份替身文件：两个 `#[path]` 入口会让 clippy 把同一个文件算作
// 被加载多次。这是本仓测试基座的既有形态（辅助文件只能放在 `tests/support/`），因此只在本入口
// 放行这一条 lint。
#[allow(clippy::duplicate_mod)]
#[path = "../../../../support/fake_services.rs"]
#[allow(dead_code)]
mod fake_services;

use std::sync::Arc;
use std::time::Duration;

use agent_runtime_contracts::execution_and_scheduling::AgentPresenter;
use agent_runtime_contracts::execution_and_scheduling::{AgentError, LoopOutcome, SubmissionId};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use core_contracts::{AgentId, CancellationToken, SessionId};
use fs_contracts::FileSystemService;
use subagent_contracts::SubagentError;
use subagent_contracts::ports::{
    TaskHandle, TaskId, TaskRuntimePort, TaskStatus, TaskTerminalStatus,
};
use subagent_contracts::subagent::{
    CallerContext, DispatchInput, SubagentForm, SubagentMetadataStore, SubagentStatus,
};
use subagent_contracts::{SubagentWorkspacePort, WorkspaceLease};

use super::*;
use crate::config::GateSettings;
use crate::subagent::dispatch::gate::DispatchGate;
use crate::subagent::execution::task::progress::SubagentProgress;
use crate::subagent::result::ledger::LedgerStoreLayer;
use crate::subagent::result::{ResultLayer, SubagentResults};
use crate::subagent::types::DispatchPlan;
use fake_services::{
    DiskFileStore, FakeAgentRuntime, FakeMetadataStore, FakeSession, FakeTaskRuntime,
    FakeWorkspace, agent_runtime_service, session_service,
};

/// 在途 activation 表用例的装配：一份表、一个运行时替身、一个任务端口替身与一份派发台账。
struct Rig {
    /// 被驱动的在途表。
    ledger: Activations,
    /// 任务端口：随每次 `track` 一起交给表。
    task_runtime: Arc<dyn TaskRuntimePort>,
    /// 进度上报表：随每次 `track` 一起交给表。
    progress: Arc<SubagentProgress>,
    /// 隔离工作副本端口：随每次 `track` 一起交给表。
    workspace_port: Arc<dyn SubagentWorkspacePort>,
    /// 运行时替身：脚本化提交报告与等待错误。
    runtime: FakeAgentRuntime,
    /// 运行时服务：每次 `track` 的入参。
    runtime_service: Arc<AgentRuntimeService>,
    /// 任务端口替身：记录每一次 `finish`。
    tasks: FakeTaskRuntime,
    /// 结果层：表把终态写回这里。
    results: Arc<dyn SubagentResults>,
    /// 门控：与结果层共享同一份派发台账，用来同步读取记录。
    gate: Arc<DispatchGate>,
    /// 本次运行的子代理标识（派发记录的键）。
    agent_id: AgentId,
    /// 本次运行的子会话标识（`wait_submission` 用）。
    session_id: SessionId,
    /// 隔离工作副本替身：跟踪隔离运行收场后是否收尾了副本。
    workspace: FakeWorkspace,
}

impl Rig {
    /// 装配一份只含指定标识的空台账与替身。
    fn new(runtime: FakeAgentRuntime, tasks: FakeTaskRuntime) -> Self {
        let gate = Arc::new(DispatchGate::new(GateSettings::from_pairs(&[])));
        let results: Arc<dyn SubagentResults> = Arc::new(ResultLayer::new(
            Arc::clone(&gate),
            Arc::new(FakeMetadataStore::new()),
        ));
        let task_runtime: Arc<dyn TaskRuntimePort> = Arc::new(tasks.clone());
        let progress = Arc::new(SubagentProgress::new(Arc::clone(&task_runtime)));
        let workspace = FakeWorkspace::available();
        let workspace_port: Arc<dyn SubagentWorkspacePort> = Arc::new(workspace.clone());
        let ledger = Activations::new(CancellationToken::new());
        let agent_id = AgentId::from("agent-1");
        let session_id = SessionId::from("agent-1");
        Self {
            ledger,
            task_runtime,
            progress,
            workspace_port,
            runtime_service: Arc::new(agent_runtime_service(runtime.clone())),
            runtime,
            tasks,
            results,
            gate,
            agent_id,
            session_id,
            workspace,
        }
    }

    /// 登记一条派发记录：终态通知要求记录已经在台账里。
    async fn register(&self) {
        self.results
            .register(plan(&self.agent_id, &self.session_id))
            .await
            .expect("the dispatch ledger accepts the plan");
    }

    /// 把一个提交交给台账跟踪。
    ///
    /// 派发记录与运行落在同一个标识上（子代理标识等于子会话标识），父会话因此也取它：这些用例
    /// 不注入持久化台账，父会话只用于定位盘上的那份记录。
    fn track(&self, submission: SubmissionId) {
        self.track_with_lease(submission, None);
    }

    /// 把一个提交连同隔离工作副本凭据交给台账跟踪。
    fn track_with_lease(&self, submission: SubmissionId, lease: Option<WorkspaceLease>) {
        self.ledger
            .track(self.tracked_run(submission, lease))
            .expect("the in-flight table is open");
    }

    /// 一次可跟踪运行的入参：测试里的运行时、结果层与三个收场端口都是同一份替身。
    fn tracked_run(&self, submission: SubmissionId, lease: Option<WorkspaceLease>) -> TrackedRun {
        TrackedRun {
            runtime: Arc::clone(&self.runtime_service),
            results: Arc::clone(&self.results),
            task_runtime: Arc::clone(&self.task_runtime),
            progress: Arc::clone(&self.progress),
            workspace: Arc::clone(&self.workspace_port),
            handle: handle(),
            submission,
            agent_id: self.agent_id.clone(),
            session_id: self.session_id.clone(),
            parent_session: self.session_id.clone(),
            lease,
        }
    }
    /// 派发台账里这条记录现在是什么状态。
    fn record_status(&self) -> Option<SubagentStatus> {
        self.gate.record(&self.agent_id).map(|record| record.status)
    }
}

/// 固定任务句柄：与任务端口替身返回的编号一致。
fn handle() -> TaskHandle {
    TaskHandle {
        task_id: TaskId::new("task-1"),
    }
}

/// 一条隔离工作副本凭据：路径只用于断言，不会碰磁盘。
fn lease(session_id: &SessionId) -> WorkspaceLease {
    WorkspaceLease {
        session_id: session_id.clone(),
        path: std::env::temp_dir()
            .join("codeagent-isolation-worktrees")
            .join(session_id.as_str()),
        branch: format!("agent/{}", session_id.as_str()),
    }
}

/// 构造一条最小可用的派发计划：记录按它登记，终态通知按它的标识定位。
fn plan(agent_id: &AgentId, parent_session: &SessionId) -> DispatchPlan {
    DispatchPlan {
        agent_id: agent_id.clone(),
        caller: CallerContext {
            session_id: parent_session.clone(),
            agent_id: AgentId::from("lead"),
            agent_type: None,
        },
        parent_session_id: parent_session.clone(),
        parent_agent_id: Some(AgentId::from("lead")),
        depth: 1,
        form: SubagentForm::Background,
        bubbles_asks: false,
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

/// 轮询等待一个异步时点成立；最多两秒，超时即判定用例失败而不是继续等。
async fn until(mut reached: impl FnMut() -> bool, description: &str) {
    for _ in 0..200 {
        if reached() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the condition {description} was never reached");
}

#[tokio::test]
async fn a_completed_report_settles_the_task_and_the_record() {
    let rig = Rig::new(FakeAgentRuntime::new(), FakeTaskRuntime::available());
    rig.register().await;
    rig.runtime.script_completed("done");
    let submission = rig.runtime.accept_submission();
    rig.track(submission);

    until(
        || rig.record_status() == Some(SubagentStatus::Completed),
        "the monitor settled the dispatch record",
    )
    .await;

    // 任务端口恰好被结算一次：终态与摘要来自运行报告。
    let finishes = rig.tasks.finishes();
    assert_eq!(finishes.len(), 1, "the task is settled exactly once");
    assert_eq!(finishes[0].0.task_id.as_str(), "task-1");
    assert_eq!(finishes[0].1.status, TaskTerminalStatus::Completed);
    assert_eq!(finishes[0].1.summary.as_deref(), Some("done"));
    assert!(
        finishes[0].1.usage.is_some(),
        "the report usage reaches the task registry"
    );

    // 派发记录也结算成同一个终态：摘要保留，终态时间写上。
    let record = rig.gate.record(&rig.agent_id).expect("a record");
    assert_eq!(record.status, SubagentStatus::Completed);
    assert_eq!(record.summary.as_deref(), Some("done"));
    assert!(record.terminal_at.is_some());
}

#[tokio::test]
async fn a_failed_report_settles_the_task_as_failed() {
    let rig = Rig::new(FakeAgentRuntime::new(), FakeTaskRuntime::available());
    rig.register().await;
    // 已执行但失败：报告说这次运行没有做成，任务就是 `Failed`。
    rig.runtime.script_run_outcome(
        LoopOutcome::Failed,
        None,
        Vec::new(),
        fake_services::default_usage(),
    );
    let submission = rig.runtime.accept_submission();
    rig.track(submission);

    until(
        || rig.record_status() == Some(SubagentStatus::Failed),
        "the monitor settled the failed run",
    )
    .await;

    let finishes = rig.tasks.finishes();
    assert_eq!(finishes.len(), 1);
    assert_eq!(finishes[0].1.status, TaskTerminalStatus::Failed);
    // 失败摘要不再是空：分类加可外传原因码，父级能据此判断卡在哪一步。这次报告没有循环
    // 错误可指，原因取固定分类。
    assert_eq!(
        finishes[0].1.summary.as_deref(),
        Some("run_failed: loop.failed")
    );
    assert!(finishes[0].1.usage.is_none());
}

#[tokio::test]
async fn a_wait_error_settles_the_task_as_failed_exactly_once() {
    let rig = Rig::new(FakeAgentRuntime::new(), FakeTaskRuntime::available());
    rig.register().await;
    rig.runtime.fail_wait(AgentError::WorkerFaulted);
    let submission = rig.runtime.accept_submission();
    rig.track(submission);

    until(
        || rig.record_status() == Some(SubagentStatus::Failed),
        "the monitor settled a wait error as failed",
    )
    .await;

    // 没有报告可看，摘要固定；任务与记录都按失败结算。
    let finishes = rig.tasks.finishes();
    assert_eq!(
        finishes.len(),
        1,
        "a wait error settles the task exactly once"
    );
    assert_eq!(finishes[0].1.status, TaskTerminalStatus::Failed);
    assert_eq!(
        finishes[0].1.summary.as_deref(),
        Some("the background run could not be awaited")
    );

    // 再等一会儿也不会出现第二次结算：监控任务只跑一次、只结算一次。
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        rig.tasks.finishes().len(),
        1,
        "a wait error never settles the task twice"
    );
    assert_eq!(rig.record_status(), Some(SubagentStatus::Failed));
}

#[tokio::test]
async fn the_registry_return_value_does_not_decide_the_recorded_state() {
    let rig = Rig::new(FakeAgentRuntime::new(), FakeTaskRuntime::available());
    rig.register().await;
    // 适配器返回"请求的状态"：并发 `stop` 抢先时它可能与登记簿的记录不一致。台账不得把它当事实。
    rig.tasks.script_finish_status(TaskStatus::Stopped);
    rig.runtime.script_completed("done");
    let submission = rig.runtime.accept_submission();
    rig.track(submission);

    until(
        || rig.record_status() == Some(SubagentStatus::Completed),
        "the monitor settled from the report",
    )
    .await;

    // 报告说完成，记录就是 `Completed`；任务端口的返回值（`Stopped`）没有改变任何结论。
    let record = rig.gate.record(&rig.agent_id).expect("a record");
    assert_eq!(record.status, SubagentStatus::Completed);
    assert_eq!(record.summary.as_deref(), Some("done"));

    // 任务端口收到的结算请求也来自报告：恰好一次 `Completed`，不是被脚本化的返回值。
    let finishes = rig.tasks.finishes();
    assert_eq!(
        finishes.len(),
        1,
        "the task is settled exactly once from the report"
    );
    assert_eq!(
        finishes[0].1.status,
        TaskTerminalStatus::Completed,
        "the request carries the report terminal, not the registry return value"
    );
}

#[tokio::test]
async fn a_claimed_termination_settles_the_record_as_terminated_without_finishing_the_task() {
    let rig = Rig::new(FakeAgentRuntime::new(), FakeTaskRuntime::available());
    rig.register().await;
    // 模拟终止方在 abort 之前完成的认领：记录被置为“终止中”。
    rig.gate
        .update_record(&rig.agent_id, |record| record.terminating = true)
        .expect("the record exists");
    rig.runtime.script_completed("done");
    let submission = rig.runtime.accept_submission();
    rig.track(submission);

    until(
        || rig.record_status() == Some(SubagentStatus::Terminated),
        "the monitor settled the claimed termination",
    )
    .await;

    // 记录写 `Terminated` 与终止链路同一句摘要；任务端口**不**被 `finish`——它的终态来自 `stop`。
    let record = rig.gate.record(&rig.agent_id).expect("a record");
    assert_eq!(record.summary.as_deref(), Some("terminated by caller"));
    assert!(record.terminal_at.is_some());
    assert!(
        rig.tasks.finishes().is_empty(),
        "a claimed termination is never settled through finish"
    );
    assert!(
        rig.tasks.stop_calls().is_empty(),
        "the ledger never calls stop"
    );
}

#[tokio::test]
async fn cancel_all_ends_the_in_flight_wait_without_draining() {
    let rig = Rig::new(FakeAgentRuntime::new(), FakeTaskRuntime::available());
    rig.register().await;
    rig.runtime.script_completed("done");
    // 让运行停在等待终态上：只有取消才能让监控任务结束。
    rig.runtime.hold_waits();
    let submission = rig.runtime.accept_submission();
    rig.track(submission);
    until(
        || rig.runtime.in_flight_waits() == 1,
        "the monitor is waiting for the terminal state",
    )
    .await;

    // 只调 `cancel_all`，不 drain：监控任务必须自己结束并丢弃等待。
    rig.ledger.cancel_all();
    tokio::time::timeout(
        Duration::from_secs(2),
        until(
            || rig.runtime.in_flight_waits() == 0,
            "the cancellation dropped the in-flight wait",
        ),
    )
    .await
    .expect("cancel_all ends a pending wait");
    assert!(
        rig.tasks.finishes().is_empty(),
        "a cancelled monitor does not fabricate a terminal state"
    );

    // 清理：drain 取走已经结束的监控任务。
    rig.ledger.drain().await;
}

#[tokio::test]
async fn tracking_after_drain_is_refused_with_the_closed_error() {
    let rig = Rig::new(FakeAgentRuntime::new(), FakeTaskRuntime::available());
    rig.register().await;
    rig.ledger.drain().await;

    // 关闭之后不能再起一个没人 join 的监控任务：拒绝并给出稳定文案。
    let submission = rig.runtime.accept_submission();
    let error = rig
        .ledger
        .track(rig.tracked_run(submission, None))
        .expect_err("a closed table refuses new runs");
    assert_eq!(
        error,
        SubagentError::Internal {
            detail: "the activations table is closed".to_owned(),
        }
    );
    assert_eq!(
        rig.runtime.wait_calls(),
        0,
        "a refused track spawns no monitor"
    );
}

#[tokio::test]
async fn a_stale_report_is_ignored_and_leaves_the_task_unsettled() {
    let rig = Rig::new(FakeAgentRuntime::new(), FakeTaskRuntime::available());
    rig.register().await;
    // 记录属于“当前这次运行”：续命把新的提交标识写回了台账。
    rig.results
        .attach_submission(&rig.agent_id, "submission-current".to_owned())
        .await
        .expect("the record exists");

    // 上一次运行的监控此刻才醒来，手里拿的是旧报告。
    let run = TrackedRun {
        runtime: Arc::clone(&rig.runtime_service),
        results: Arc::clone(&rig.results),
        task_runtime: Arc::clone(&rig.task_runtime),
        progress: Arc::clone(&rig.progress),
        workspace: Arc::clone(&rig.workspace_port),
        handle: handle(),
        submission: SubmissionId::from("submission-previous"),
        agent_id: rig.agent_id.clone(),
        session_id: rig.session_id.clone(),
        parent_session: rig.session_id.clone(),
        lease: Some(lease(&rig.session_id)),
    };
    let path = settle(&run, Settled::not_awaited()).await;

    assert!(
        matches!(path, SettlePath::Stale),
        "a report that does not name the current submission is stale"
    );
    assert!(
        rig.tasks.finishes().is_empty(),
        "a stale report must not settle the task of the current run"
    );
    assert!(
        rig.workspace.releases().is_empty(),
        "a stale report must not release the isolation worktree the resumed run uses"
    );
    let record = rig.gate.record(&rig.agent_id).expect("a record");
    assert_eq!(
        record.status,
        SubagentStatus::Pending,
        "a stale report does not end the current run"
    );
    assert!(record.terminal_at.is_none());
}

#[tokio::test]
async fn an_unreadable_ledger_record_leaves_the_task_unsettled() {
    // 记录不在内存、盘上又读不出来（这里用已取消的域内令牌让 fs 直接报错）：这**不是**“记录
    // 不存在”，不能据此把任务写成完成或失败。
    let tasks = FakeTaskRuntime::available();
    let gate = Arc::new(DispatchGate::new(GateSettings::from_pairs(&[])));
    let directory = tempfile::TempDir::new().expect("a temporary directory is available");
    let session = FakeSession::with_data_root(directory.path().to_path_buf());
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let ledger = Arc::new(LedgerStoreLayer::new(
        Arc::new(FileSystemService::new(DiskFileStore::new())),
        Arc::new(session_service(session)),
        cancelled,
    ));
    let results: Arc<dyn SubagentResults> = Arc::new(ResultLayer::with_ledger(
        Arc::clone(&gate),
        ledger,
        Arc::new(FakeMetadataStore::new()) as Arc<dyn SubagentMetadataStore>,
    ));
    let task_runtime: Arc<dyn TaskRuntimePort> = Arc::new(tasks.clone());
    let progress = Arc::new(SubagentProgress::new(Arc::clone(&task_runtime)));
    let workspace_port: Arc<dyn SubagentWorkspacePort> = Arc::new(FakeWorkspace::available());
    let run = TrackedRun {
        runtime: Arc::new(agent_runtime_service(FakeAgentRuntime::new())),
        results: Arc::clone(&results),
        task_runtime,
        progress,
        workspace: Arc::clone(&workspace_port),
        handle: handle(),
        submission: SubmissionId::from("submission-1"),
        agent_id: AgentId::from("agent-1"),
        session_id: SessionId::from("agent-1"),
        parent_session: SessionId::from("parent"),
        lease: None,
    };
    let path = settle(&run, Settled::not_awaited()).await;

    assert!(
        matches!(path, SettlePath::Unreadable),
        "a read failure is not a missing record"
    );
    assert!(
        tasks.finishes().is_empty(),
        "an unreadable record must not settle the task: the run may still be progressing"
    );
}

#[tokio::test]
async fn a_missing_record_still_settles_the_task() {
    // 与上一条对照：记录**确实**不在台账里时，任务不能悬着，仍按报告结算。
    let tasks = FakeTaskRuntime::available();
    let gate = Arc::new(DispatchGate::new(GateSettings::from_pairs(&[])));
    let results: Arc<dyn SubagentResults> = Arc::new(ResultLayer::new(
        Arc::clone(&gate),
        Arc::new(FakeMetadataStore::new()),
    ));
    let task_runtime: Arc<dyn TaskRuntimePort> = Arc::new(tasks.clone());
    let progress = Arc::new(SubagentProgress::new(Arc::clone(&task_runtime)));
    let workspace = FakeWorkspace::available();
    let workspace_port: Arc<dyn SubagentWorkspacePort> = Arc::new(workspace.clone());
    let run = TrackedRun {
        runtime: Arc::new(agent_runtime_service(FakeAgentRuntime::new())),
        results: Arc::clone(&results),
        task_runtime,
        progress,
        workspace: Arc::clone(&workspace_port),
        handle: handle(),
        submission: SubmissionId::from("submission-1"),
        agent_id: AgentId::from("agent-1"),
        session_id: SessionId::from("agent-1"),
        parent_session: SessionId::from("parent"),
        lease: Some(lease(&SessionId::from("agent-1"))),
    };
    let path = settle(&run, Settled::not_awaited()).await;

    assert!(matches!(path, SettlePath::MissingRecord));
    assert_eq!(
        tasks.finishes().len(),
        1,
        "without a dispatch record the task is still settled once"
    );
    assert_eq!(
        workspace.releases(),
        vec![SessionId::from("agent-1")],
        "a missing record settles the run and releases its isolation worktree"
    );
}

#[tokio::test]
async fn cancel_all_and_drain_join_a_monitor_that_never_settles() {
    let rig = Rig::new(FakeAgentRuntime::new(), FakeTaskRuntime::available());
    rig.register().await;
    rig.runtime.script_completed("done");
    // 让运行停在等待终态上：监控任务因此不会自己结束。
    rig.runtime.hold_waits();
    let submission = rig.runtime.accept_submission();
    rig.track(submission);

    until(
        || rig.runtime.in_flight_waits() == 1,
        "the monitor is waiting for the terminal state",
    )
    .await;

    // 先取消再 join：drain 必须等监控任务真的结束，而不是等到运行收场（这里它永远不会收场）。
    let drained = tokio::time::timeout(Duration::from_secs(2), async {
        rig.ledger.cancel_all();
        rig.ledger.drain().await;
    })
    .await;
    assert!(
        drained.is_ok(),
        "drain returns once the cancelled monitor ends instead of waiting for the run"
    );
    assert_eq!(
        rig.runtime.in_flight_waits(),
        0,
        "the cancellation drops the in-flight wait future"
    );
    assert!(
        rig.tasks.finishes().is_empty(),
        "a cancelled monitor does not fabricate a terminal state"
    );
    assert_eq!(rig.runtime.wait_calls(), 1);

    // 幂等：第二次 drain 取走的是空任务集合，立即返回。
    let again = tokio::time::timeout(Duration::from_millis(100), rig.ledger.drain()).await;
    assert!(again.is_ok(), "drain is idempotent");
}

#[tokio::test]
async fn a_settled_background_run_releases_its_isolation_worktree() {
    // 隔离运行收场后，副本必须由台账收尾：没有未提交变更就删除、有变更就保留。
    // 收尾发生在结算之后，因此这里等的是替身上的收尾记录，而不是返回值。
    let rig = Rig::new(FakeAgentRuntime::new(), FakeTaskRuntime::available());
    rig.register().await;
    rig.runtime.script_completed("done");
    let submission = rig.runtime.accept_submission();
    rig.track_with_lease(submission, Some(lease(&rig.session_id)));

    until(
        || !rig.workspace.releases().is_empty(),
        "the isolation worktree is released after the run settles",
    )
    .await;
    assert_eq!(
        rig.workspace.releases(),
        vec![rig.session_id.clone()],
        "the worktree of the settled run is released exactly once"
    );
    assert_eq!(
        rig.tasks.finishes().len(),
        1,
        "the task is still settled exactly once"
    );
}
