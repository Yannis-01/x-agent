//! 协调器的端到端行为，以及结果层与恢复层的行为：派发 → 登记台账 → 终态通知 →
//! 查询/列表/批量等待 → 终止 → 续命恢复。
//!
//! 上游服务用 `tests/support` 里的内存替身；断言落在“替身记录了什么”与“返回值投影成什么”上，
//! 不依赖实现内部结构。前半部分是协调器（Task 15）的链路：定义解析、门控、执行与台账由它自己
//! 串起来；后半部分继续用结果层与恢复层的公开入口固定它们各自的契约。

mod support;

use std::sync::Arc;
use std::time::Duration;

use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, AgentId as RuntimeAgentId, AgentKind, AgentOptions, AgentPresenter, LoopOutcome,
    Prompt,
};
use context_management_contracts::session::{ForkMode, ForkOutcome};
use core_contracts::{AgentId, SessionId};
use subagent_contracts::SubagentError;
use subagent_contracts::ports::{CancelOrigin, TaskTerminalStatus};
use subagent_contracts::subagent::{
    CallerContext, DispatchResult, RecoveryCandidateStatus, Subagent, SubagentStatus,
    TerminateResult,
};
use support::fake_services::{FakeTaskRuntime, default_usage};
use support::harness::{Harness, background_input, caller, inherit_input, input};

use codeagent_plugin_subagent::subagent::recovery::SubagentRecovery;
use codeagent_plugin_subagent::subagent::result::{RESULT_MAX_CHARS, SubagentResults};
use codeagent_plugin_subagent::subagent::types::DispatchPlan;

/// 解析一次派发并把它的计划登记进台账，返回计划供后续断言。
async fn dispatch_and_register(harness: &Harness, task_prompt: &str) -> DispatchPlan {
    harness
        .dispatch_sync(input(task_prompt), caller())
        .await
        .expect("the fake runtime completes the run");
    let plan = harness.last_plan().expect("a dispatch produces a plan");
    harness
        .results()
        .register(plan.clone())
        .await
        .expect("the ledger accepts the plan");
    plan
}

/// 把一条记录标成带失败类型的失败终态。
///
/// 失败类型由协调器按上游错误码写入（executor/coordinator 负责），结果层与恢复层都只读它；
/// 这里先走公开的通知入口写终态，再补上协调器那一列。
async fn fail_with_type(harness: &Harness, plan: &DispatchPlan, error_type: &str, summary: &str) {
    let results = harness.results();
    results
        .notify_terminal(&plan.agent_id, SubagentStatus::Failed, Some(summary))
        .await
        .expect("the failure is stored");
    let gate = harness.gate();
    let mut record = gate.record(&plan.agent_id).expect("a record");
    record.error_type = Some(error_type.to_owned());
    let parent_session = record.plan.parent_session_id.clone();
    gate.upsert_record(&parent_session, record);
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

/// 用例里的父会话：与 [`caller`] 的会话同值。
///
/// 本文件的装配没有注入持久化台账，父会话只用于定位盘上的那份记录（内存未命中时）。
fn parent() -> SessionId {
    caller().session_id
}

#[tokio::test]
async fn a_coordinated_dispatch_releases_its_gate_slot_and_completes_the_ledger() {
    let harness = Harness::new();
    let subagent = Arc::new(harness.coordinator());

    // 把同步运行的等待挂住：此时派发已经占住槽位，`execute` 还没有返回。
    harness.runtime.hold_waits();
    let dispatch = {
        let subagent = Arc::clone(&subagent);
        tokio::spawn(async move { subagent.dispatch(input("hi"), caller()).await })
    };
    until(
        || !harness.runtime.requests().is_empty(),
        "the synchronous dispatch submitted its run",
    )
    .await;

    // 关键断言：槽位在运行期间被占住（`Drop` 兜不住一个还活着的槽位），因此下面的 0 只能来自
    // `execute` 之后的显式释放——把释放挪到 `execute` 之前，这里就会是 0 而不是 1。
    assert_eq!(
        harness.gate().running(&caller().session_id),
        1,
        "the gate slot is held while the execute call is in flight"
    );
    let in_flight = harness
        .results()
        .list(&caller().session_id)
        .await
        .expect("a list of the parent session");
    assert_eq!(in_flight.len(), 1, "the record exists before the run ends");
    assert_eq!(
        in_flight[0].status,
        SubagentStatus::Pending,
        "the synchronous record is not rewritten before its run ends"
    );

    harness.runtime.release_waits();
    let result = dispatch
        .await
        .expect("the spawned task does not panic")
        .expect("the fake runtime completes the run");
    let DispatchResult::Sync(sync) = result else {
        panic!("the default harness can only dispatch synchronously");
    };

    // 同步形态在整次运行结束后才返回，槽位在返回时归还（裁决 48）。
    assert_eq!(
        harness.gate().running(&caller().session_id),
        0,
        "the gate slot is released once the synchronous run returns"
    );

    // 台账由协调器自己登记与结算：记录在、终态完成、摘要是回复正文。
    let record = harness
        .results()
        .get_result(&parent(), &sync.agent_id)
        .await
        .expect("the coordinator registers a record before running");
    assert_eq!(record.status, SubagentStatus::Completed);
    assert_eq!(record.summary.as_deref(), Some("done"));
    assert!(record.terminal_at.is_some());
    assert!(record.error_type.is_none());

    // 同步形态也在 `run_agent` 受理之后把提交标识写回台账：列表因此能对齐运行时里的这次提交。
    let listed = harness
        .results()
        .list(&caller().session_id)
        .await
        .expect("a list of the parent session");
    assert_eq!(listed.len(), 1);
    assert!(
        listed[0]
            .submission_id
            .as_deref()
            .is_some_and(|submission_id| !submission_id.is_empty()),
        "the synchronous submission is recorded: {listed:?}"
    );
}

#[tokio::test]
async fn a_gate_rejection_creates_no_session_and_no_record() {
    let harness = Harness::new();
    let subagent = harness.coordinator();
    let parent_session = SessionId::from("parent-session");
    let deep = CallerContext {
        session_id: parent_session.clone(),
        agent_id: AgentId::from("nested"),
        agent_type: None,
    };
    // 调用方自身已经在最大深度上：再派发一层就被门控拒绝（深度 6 > 上限 5）。
    harness.gate().record_depth(&deep.agent_id, 5);

    let error = subagent
        .dispatch(input("hi"), deep)
        .await
        .expect_err("the depth gate rejects the dispatch");
    assert_eq!(error.code(), "nested_depth_exceeded");

    // 拒绝发生在登记与执行之前：没有子会话、没有提交、没有台账记录、没有占槽位。
    assert!(
        harness.session.created_sessions().is_empty(),
        "a rejected dispatch creates no child session"
    );
    assert!(
        harness.runtime.requests().is_empty(),
        "a rejected dispatch submits no run"
    );
    let listed = harness
        .results()
        .list(&parent_session)
        .await
        .expect("a list of the parent session");
    assert!(listed.is_empty(), "a rejected dispatch leaves no record");
    assert_eq!(harness.gate().running(&parent_session), 0);
}

#[tokio::test]
async fn a_failed_sync_execution_is_recorded_and_the_original_error_is_returned() {
    let harness = Harness::new();
    harness.runtime.fail_run(AgentError::WorkerFaulted);
    let subagent = harness.coordinator();

    let error = subagent
        .dispatch(input("hi"), caller())
        .await
        .expect_err("a faulted run is not a success");
    // 原错误不被吞掉：错误码与上游原文都保持原样。
    assert_eq!(error.code(), "runtime");
    assert!(
        error.to_string().contains("agent.runtime.worker_faulted"),
        "the original error is returned: {error}"
    );

    let listed = harness
        .results()
        .list(&caller().session_id)
        .await
        .expect("a list of the parent session");
    assert_eq!(listed.len(), 1, "a failed dispatch is still registered");
    let record = harness
        .results()
        .get_result(&parent(), &listed[0].agent_id)
        .await
        .expect("a record");
    assert_eq!(record.status, SubagentStatus::Failed);
    assert_eq!(
        record.error_type.as_deref(),
        Some("runtime"),
        "the failure type is the stable error code"
    );
    assert!(record.terminal_at.is_some());
    assert_eq!(harness.gate().running(&caller().session_id), 0);
}

#[tokio::test]
async fn a_cancelled_run_is_recorded_as_terminated() {
    let harness = Harness::new();
    harness.runtime.script_cancelled_before_start();
    let subagent = harness.coordinator();

    let error = subagent
        .dispatch(input("hi"), caller())
        .await
        .expect_err("a cancelled run is not a success");
    assert_eq!(error.code(), "cancelled");

    // 取消不是失败：台账写 `Terminated`，失败分类仍保留稳定错误码。
    let listed = harness
        .results()
        .list(&caller().session_id)
        .await
        .expect("a list of the parent session");
    let record = harness
        .results()
        .get_result(&parent(), &listed[0].agent_id)
        .await
        .expect("a record");
    assert_eq!(record.status, SubagentStatus::Terminated);
    assert_eq!(record.error_type.as_deref(), Some("cancelled"));
    assert!(record.terminal_at.is_some());
}

#[tokio::test]
async fn a_background_dispatch_is_recorded_as_running() {
    let harness = Harness::with_background(FakeTaskRuntime::available());
    // 让运行停在等待终态上：受理即 `Running` 的时点才可观察，后台监控台账不会抢先结算。
    harness.runtime.hold_waits();
    let subagent = harness.coordinator();

    let DispatchResult::Background(background) = tokio::time::timeout(
        Duration::from_secs(2),
        subagent.dispatch(background_input(), caller()),
    )
    .await
    .expect("an accepted background dispatch returns without waiting for the terminal state")
    .expect("the task runtime accepts the registration") else {
        panic!("an available task runtime returns the background result");
    };

    // 裁决 51：受理即 `Running`，查询与列表都不会把正在跑的后台子代理报成“还没开始”。
    let record = harness
        .results()
        .get_result(&parent(), &background.agent_id)
        .await
        .expect("a record");
    assert_eq!(record.status, SubagentStatus::Running);
    assert_eq!(
        record.task_id.as_ref().map(|task_id| task_id.as_str()),
        background.task_id.as_ref().map(|task_id| task_id.as_str()),
        "the registered task id is recorded for later termination"
    );
    assert!(
        record.terminal_at.is_none(),
        "an accepted background run is not terminal"
    );

    let listed = harness
        .results()
        .list(&caller().session_id)
        .await
        .expect("a list of the parent session");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].status, SubagentStatus::Running);
    // 后台形态在 `run_agent` 受理之后同样写回提交标识：终止与查询都靠它对上这次尝试。
    assert!(
        listed[0]
            .submission_id
            .as_deref()
            .is_some_and(|submission_id| !submission_id.is_empty()),
        "the background submission is recorded: {listed:?}"
    );

    // 代次退出：取消并 join 监控任务，不留下游离的等待。
    let ledger = harness.activations();
    ledger.cancel_all();
    ledger.drain().await;
}

#[tokio::test]
async fn terminating_an_unknown_agent_reports_agent_not_found() {
    let harness = Harness::new();
    let subagent = harness.coordinator();

    let error = subagent
        .terminate(&caller(), &AgentId::from("ghost"))
        .await
        .expect_err("an agent without a record cannot be terminated");
    assert_eq!(
        error,
        SubagentError::AgentNotFound {
            agent_id: "ghost".to_owned(),
        }
    );
    assert!(
        harness.runtime.aborts().is_empty(),
        "nothing is aborted for an unknown agent"
    );
    assert!(harness.runtime.disposes().is_empty());
}

#[tokio::test]
async fn terminating_a_foreign_agent_is_refused_without_touching_it() {
    let harness = Harness::with_background(FakeTaskRuntime::available());
    // 让运行停在等待终态上：监控任务不会在归属校验之前把记录结算成终态。
    harness.runtime.hold_waits();
    let subagent = harness.coordinator();
    let DispatchResult::Background(background) = subagent
        .dispatch(background_input(), caller())
        .await
        .expect("the task runtime accepts the registration")
    else {
        panic!("an available task runtime returns the background result");
    };
    let foreign = CallerContext {
        session_id: caller().session_id,
        agent_id: AgentId::from("someone-else"),
        agent_type: None,
    };

    let error = subagent
        .terminate(&foreign, &background.agent_id)
        .await
        .expect_err("only the dispatching agent may terminate it");
    assert_eq!(
        error,
        SubagentError::NotOwner {
            agent_id: background.agent_id.to_string(),
        }
    );

    // 归属拒绝先于任何运行时动作：子代理不受影响，继续在自己的状态上运行。
    assert!(harness.runtime.aborts().is_empty());
    assert!(harness.runtime.disposes().is_empty());
    let record = harness
        .results()
        .get_result(&parent(), &background.agent_id)
        .await
        .expect("a record");
    assert!(
        !matches!(
            record.status,
            SubagentStatus::Completed | SubagentStatus::Failed | SubagentStatus::Terminated
        ),
        "a refused termination leaves the live agent running"
    );

    // 归属是“代理 + 会话”两件事：同一个代理标识、不同父会话同样不是所有者。
    let elsewhere = CallerContext {
        session_id: SessionId::from("other-session"),
        agent_id: caller().agent_id,
        agent_type: None,
    };
    let error = subagent
        .terminate(&elsewhere, &background.agent_id)
        .await
        .expect_err("a caller from another session does not own it");
    assert_eq!(
        error,
        SubagentError::NotOwner {
            agent_id: background.agent_id.to_string(),
        }
    );
    assert!(harness.runtime.aborts().is_empty());

    let ledger = harness.activations();
    ledger.cancel_all();
    ledger.drain().await;
}

#[tokio::test]
async fn terminating_a_live_agent_aborts_then_disposes_and_settles_the_ledger() {
    let harness = Harness::with_background(FakeTaskRuntime::available());
    // 让运行停在等待终态上：终止链路的终态写入先落地，监控任务不会抢先写成 `Completed`。
    harness.runtime.hold_waits();
    let subagent = harness.coordinator();
    let DispatchResult::Background(background) = subagent
        .dispatch(background_input(), caller())
        .await
        .expect("the task runtime accepts the registration")
    else {
        panic!("an available task runtime returns the background result");
    };

    // 异步形态在受理后立即返回：运行仍在进行，槽位已按裁决 48 归还。
    assert_eq!(
        harness.gate().running(&caller().session_id),
        0,
        "an asynchronous form releases its slot as soon as the execution returns"
    );

    let terminated = subagent
        .terminate(&caller(), &background.agent_id)
        .await
        .expect("the owner may terminate it");
    assert_eq!(
        terminated,
        TerminateResult {
            agent_id: background.agent_id.clone(),
            status: SubagentStatus::Terminated,
            aborted: true,
            disposed: true,
        }
    );

    // 先 abort 再 dispose，各一次，都作用在同一子会话上；子代理标识就是子会话标识。
    let child_session = SessionId::from(background.agent_id.as_str());
    assert_eq!(harness.runtime.aborts(), vec![child_session.clone()]);
    assert_eq!(harness.runtime.disposes(), vec![child_session]);
    // 后台任务按父级来源终止一次（记录里带着任务编号）。
    assert_eq!(
        harness.tasks.stop_calls(),
        vec![(
            background
                .task_id
                .clone()
                .expect("a background result carries the registered task id"),
            CancelOrigin::Parent
        )]
    );

    let record = harness
        .results()
        .get_result(&parent(), &background.agent_id)
        .await
        .expect("a record");
    assert_eq!(record.status, SubagentStatus::Terminated);
    assert_eq!(record.summary.as_deref(), Some("terminated by caller"));
    assert!(record.terminal_at.is_some());

    // 终止先写终态、监控任务被取消：不会再有一条结算把记录改回 `Completed`。
    let ledger = harness.activations();
    ledger.cancel_all();
    ledger.drain().await;
    let record = harness
        .results()
        .get_result(&parent(), &background.agent_id)
        .await
        .expect("a record");
    assert_eq!(
        record.status,
        SubagentStatus::Terminated,
        "the cancellation never rewrites the terminal state written by the termination path"
    );
}

#[tokio::test]
async fn terminate_wins_the_settlement_race_when_the_run_report_arrives_during_abort() {
    let harness = Harness::with_background(FakeTaskRuntime::available());
    // 中断即交付终态：abort 会放行挂起的等待，并等监控任务真的收场再返回。这正是要复现的时序
    // ——监控任务在终止方认领之后、`stop` 之前从运行报告醒来。
    harness.runtime.hold_waits();
    harness.runtime.script_abort_settles_waits();
    let subagent = harness.coordinator();
    let DispatchResult::Background(background) = subagent
        .dispatch(background_input(), caller())
        .await
        .expect("the task runtime accepts the registration")
    else {
        panic!("an available task runtime returns the background result");
    };
    until(
        || harness.runtime.in_flight_waits() == 1,
        "the monitor is waiting for the terminal state",
    )
    .await;

    let terminated = subagent
        .terminate(&caller(), &background.agent_id)
        .await
        .expect("the owner may terminate a live agent");
    assert_eq!(terminated.status, SubagentStatus::Terminated);

    // 运行报告在 abort 期间到达，收场仍是 `Terminated`：认领（`terminating`）赢了报告，
    // 不依赖两个异步任务谁先被调度。
    let record = harness
        .results()
        .get_result(&parent(), &background.agent_id)
        .await
        .expect("a record");
    assert_eq!(record.status, SubagentStatus::Terminated);
    assert_eq!(record.summary.as_deref(), Some("terminated by caller"));
    assert!(record.terminal_at.is_some());

    // 任务登记簿的终态来自终止链路的 `stop`（恰好一次），不是监控台账的 `finish(Completed)`：
    // 被认领的运行不再经过 `finish`，否则登记簿会先记成完成再被 stop 覆盖。
    assert_eq!(
        harness.tasks.stop_calls(),
        vec![(
            background
                .task_id
                .clone()
                .expect("a background result carries the registered task id"),
            CancelOrigin::Parent
        )],
        "the task is stopped once by the termination path"
    );
    assert!(
        harness.tasks.finishes().is_empty(),
        "a claimed termination is never settled through finish"
    );

    harness.activations().drain().await;
}

#[tokio::test]
async fn terminating_an_already_terminal_agent_makes_no_runtime_calls() {
    let harness = Harness::new();
    let subagent = harness.coordinator();
    let DispatchResult::Sync(sync) = subagent
        .dispatch(input("hi"), caller())
        .await
        .expect("the fake runtime completes the run")
    else {
        panic!("the default harness can only dispatch synchronously");
    };

    let terminated = subagent
        .terminate(&caller(), &sync.agent_id)
        .await
        .expect("terminating a settled agent is idempotent");
    assert_eq!(
        terminated,
        TerminateResult {
            agent_id: sync.agent_id.clone(),
            status: SubagentStatus::Completed,
            aborted: false,
            disposed: false,
        }
    );

    // 已经收场的子代理没有可中断的 Run，也没有可结算的排队输入。
    assert!(harness.runtime.aborts().is_empty());
    assert!(harness.runtime.disposes().is_empty());
    let record = harness
        .results()
        .get_result(&parent(), &sync.agent_id)
        .await
        .expect("a record");
    assert_eq!(
        record.status,
        SubagentStatus::Completed,
        "an idempotent termination does not rewrite the terminal state"
    );
}

#[tokio::test]
async fn listing_and_waiting_stay_inside_the_asked_parent_session() {
    let harness = Harness::new();
    let subagent = Arc::new(harness.coordinator());
    let parent_a = CallerContext {
        session_id: SessionId::from("parent-a"),
        agent_id: AgentId::from("lead-a"),
        agent_type: None,
    };
    let parent_b = CallerContext {
        session_id: SessionId::from("parent-b"),
        agent_id: AgentId::from("lead-b"),
        agent_type: None,
    };
    let DispatchResult::Sync(from_a) = subagent
        .dispatch(input("first"), parent_a.clone())
        .await
        .expect("the first parent dispatches")
    else {
        panic!("the default harness can only dispatch synchronously");
    };
    let DispatchResult::Sync(from_b) = subagent
        .dispatch(input("second"), parent_b.clone())
        .await
        .expect("the second parent dispatches")
    else {
        panic!("the default harness can only dispatch synchronously");
    };

    let listed = subagent
        .list_subagents(&parent_a.session_id)
        .await
        .expect("a list of the first parent");
    assert_eq!(listed.len(), 1, "listing never leaks another parent");
    assert_eq!(listed[0].agent_id, from_a.agent_id);
    assert_eq!(listed[0].parent_session_id, parent_a.session_id);

    let listed = subagent
        .list_subagents(&parent_b.session_id)
        .await
        .expect("a list of the second parent");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].agent_id, from_b.agent_id);

    // 批量等待只按入参标识取快照：问到谁就只回谁。
    let waited = subagent
        .wait_subagents(
            &parent_a.session_id,
            std::slice::from_ref(&from_a.agent_id),
            Some(Duration::from_millis(50)),
        )
        .await
        .expect("a snapshot of the asked agent");
    assert_eq!(waited.len(), 1);
    assert_eq!(waited[0].agent_id, from_a.agent_id);

    // 跨父会话的查询、等待与续命都按 `(父会话, 子代理)` 定位：记录属于另一个父会话，从 parent-a
    // 问就是“没有这条记录”，而不是把 parent-b 的结果交出去。
    let error = subagent
        .get_subagent_result(&parent_a.session_id, &from_b.agent_id)
        .await
        .expect_err("a result is never read across parent sessions");
    assert_eq!(error.code(), "agent_not_found");

    let error = subagent
        .wait_subagents(
            &parent_a.session_id,
            std::slice::from_ref(&from_b.agent_id),
            Some(Duration::from_millis(50)),
        )
        .await
        .expect_err("waiting never crosses parent sessions");
    assert_eq!(error.code(), "agent_not_found");

    let error = subagent
        .resume_stopped(&parent_a.session_id, &from_b.agent_id, "continue")
        .await
        .expect_err("a resume never crosses parent sessions");
    assert_eq!(
        error.code(),
        "session_record_missing",
        "a record that belongs to another parent session is not resumable from here"
    );

    // 越界调用没有改动 parent-b 的记录：它仍然可以按自己的父会话查到终态。
    let owned = subagent
        .get_subagent_result(&parent_b.session_id, &from_b.agent_id)
        .await
        .expect("the owner still sees its own record");
    assert_eq!(owned.status, SubagentStatus::Completed);
}

#[tokio::test]
async fn a_resume_in_flight_blocks_a_second_resume_of_the_same_agent() {
    let harness = Harness::new();
    let plan = dispatch_and_register(&harness, "say hi").await;
    fail_with_type(&harness, &plan, "rate_limit", "too many requests").await;
    let submitted_before = harness.runtime.requests().len();

    // 让续命启动的运行停在 `wait_submission` 上，制造“续命在途”的时点。
    harness.runtime.hold_waits();
    let subagent = Arc::new(harness.coordinator());
    let first = {
        let subagent = Arc::clone(&subagent);
        let agent_id = plan.agent_id.clone();
        tokio::spawn(async move {
            subagent
                .resume_stopped(&parent(), &agent_id, "continue the review")
                .await
        })
    };
    until(
        || {
            harness
                .gate()
                .record(&plan.agent_id)
                .is_some_and(|record| record.status == SubagentStatus::Running)
                && harness.runtime.requests().len() > submitted_before
        },
        "the first resume reached its in-flight run",
    )
    .await;

    // 占位发生在提交运行之前：并发到达的第二次续命当场被拒，也不会再提交一次运行。
    let error = subagent
        .resume_stopped(&parent(), &plan.agent_id, "continue again")
        .await
        .expect_err("a running agent cannot be resumed twice");
    assert_eq!(
        error,
        SubagentError::Internal {
            detail: "the subagent is already running".to_owned(),
        }
    );
    assert_eq!(
        harness.runtime.requests().len(),
        submitted_before + 1,
        "the refused resume submits nothing"
    );

    // 第一次续命还没有收场：台账不能提前显示 `Completed`。
    let in_flight = harness.gate().record(&plan.agent_id).expect("a record");
    assert_eq!(in_flight.status, SubagentStatus::Running);
    assert!(in_flight.terminal_at.is_none());

    harness.runtime.release_waits();
    let resumed = first
        .await
        .expect("the spawned task does not panic")
        .expect("the in-flight resume settles");
    assert_eq!(resumed.status, SubagentStatus::Completed);

    let settled = harness.gate().record(&plan.agent_id).expect("a record");
    assert_eq!(settled.status, SubagentStatus::Completed);
    assert_eq!(settled.summary.as_deref(), Some("done"));
}

#[tokio::test]
async fn a_completed_subagent_can_be_read_back_and_listed() {
    let harness = Harness::new();
    let plan = dispatch_and_register(&harness, "say hi").await;
    let results = harness.results();

    let pending = results
        .get_result(&parent(), &plan.agent_id)
        .await
        .expect("a result");
    assert_eq!(pending.status, SubagentStatus::Pending);
    assert!(pending.terminal_at.is_none());

    results
        .notify_terminal(&plan.agent_id, SubagentStatus::Completed, Some("done"))
        .await
        .expect("the terminal state is stored");

    let result = results
        .get_result(&parent(), &plan.agent_id)
        .await
        .expect("a result");
    assert_eq!(result.agent_id, plan.agent_id);
    assert_eq!(result.status, SubagentStatus::Completed);
    assert_eq!(result.summary.as_deref(), Some("done"));
    assert!(result.terminal_at.is_some());
    assert!(
        result.output_path.is_none(),
        "the result layer keeps no output location"
    );

    let listed = results
        .list(&plan.parent_session_id)
        .await
        .expect("a list of the parent session");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].agent_id, plan.agent_id);
    assert_eq!(listed[0].status, SubagentStatus::Completed);
    assert_eq!(listed[0].description, plan.input.description);
}

#[tokio::test]
async fn a_long_result_is_stored_truncated_keeping_the_tail() {
    let harness = Harness::new();
    let plan = dispatch_and_register(&harness, "say hi").await;
    let results = harness.results();
    let long = format!("{}{}", "x".repeat(RESULT_MAX_CHARS), "TAIL");

    results
        .notify_terminal(&plan.agent_id, SubagentStatus::Completed, Some(&long))
        .await
        .expect("a long summary is accepted");

    let stored = results
        .get_result(&parent(), &plan.agent_id)
        .await
        .expect("a result")
        .summary
        .expect("a summary");
    assert!(stored.ends_with("TAIL"), "the tail is what survives");
    assert_eq!(stored.chars().count(), RESULT_MAX_CHARS);
    assert!(stored.starts_with('…'));
}

#[tokio::test]
async fn waiting_on_a_running_subagent_returns_its_snapshot_when_the_timeout_elapses() {
    let harness = Harness::new();
    let first = dispatch_and_register(&harness, "say hi").await;
    let second = dispatch_and_register(&harness, "say hi again").await;
    let results = harness.results();
    results
        .notify_terminal(&first.agent_id, SubagentStatus::Completed, Some("done"))
        .await
        .expect("the terminal state is stored");

    let waited = results
        .wait_many(
            &parent(),
            &[first.agent_id.clone(), second.agent_id.clone()],
            Some(Duration::from_millis(60)),
        )
        .await
        .expect("a timeout is not an error");

    assert_eq!(waited.len(), 2);
    assert_eq!(waited[0].status, SubagentStatus::Completed);
    assert_eq!(waited[1].status, SubagentStatus::Pending);
    assert!(waited[1].terminal_at.is_none());
}

#[tokio::test]
async fn resuming_reuses_the_recorded_options_and_closes_the_ledger() {
    let harness = Harness::new();
    let plan = dispatch_and_register(&harness, "say hi").await;
    fail_with_type(&harness, &plan, "rate_limit", "too many requests").await;

    // 续命的那次运行成功：替身脚本对每次受理取快照，因此这里只影响下一次提交。
    harness.runtime.script_completed("resumed");
    let resumed = harness
        .recovery()
        .resume_stopped(&parent(), &plan.agent_id, "continue the review")
        .await
        .expect("the stopped agent is resumed");

    // 续命复用同一子代理身份、同一子会话：返回的 submission 是第二次提交。
    assert_eq!(resumed.agent_id, plan.agent_id);
    assert_eq!(resumed.submission_id, "submission-1");
    assert_eq!(
        resumed.status,
        SubagentStatus::Completed,
        "the returned status is the one the ledger reached"
    );

    // 会话是打开的，不是新建的：续命不能重走建会话（那会撞成 AlreadyExists）。
    assert_eq!(
        harness.session.opened_sessions(),
        vec![SessionId::from(plan.agent_id.as_str())]
    );
    assert_eq!(harness.session.created_sessions().len(), 1);

    // 选项逐字段来自记录里的计划：替身对同一实例的选项做整体比较，不一致会直接报冲突。
    let requests = harness.runtime.requests();
    assert_eq!(requests.len(), 2);
    let resumed_request = &requests[1];
    assert_eq!(
        resumed_request.session_id,
        SessionId::from(plan.agent_id.as_str())
    );
    assert_eq!(resumed_request.prompt, Prompt::text("continue the review"));
    // 轮次预算按记录里的计划重建：续命是同一身份上的新一次 Run，上限不能悄悄消失。
    assert_eq!(plan.presenter.max_turns, Some(7));
    assert_eq!(resumed_request.limits.max_turns, plan.presenter.max_turns);
    let expected = AgentOptions {
        agent_id: RuntimeAgentId::from(plan.agent_id.as_str()),
        parent_agent_id: plan
            .parent_agent_id
            .as_ref()
            .map(|agent_id| RuntimeAgentId::from(agent_id.as_str())),
        agent_name: plan.definition_name.clone(),
        agent_type: plan
            .input
            .agent_type
            .clone()
            .unwrap_or_else(|| "general-purpose".to_owned()),
        // 同步形态的派发形态：续命按原计划重建选项，形态必须逐字一致。
        agent_kind: Some(AgentKind::Sync),
        system_prompt: plan.system_prompt.clone(),
        extras: Default::default(),
        presenter: plan.presenter.clone(),
        source: "subagent".to_owned(),
    };
    assert_eq!(resumed_request.agent_options, expected);

    // 台账反映这次续命后的运行终态，而不是停在旧的失败上。
    let record = harness
        .gate()
        .record(&plan.agent_id)
        .expect("the record is still there");
    assert_eq!(record.status, resumed.status);
    assert_eq!(record.summary.as_deref(), Some("resumed"));
    assert!(record.terminal_at.is_some());
    assert!(
        record.error_type.is_none(),
        "the old failure type is cleared"
    );
    // 续命是同一身份上的新一次运行：记录里的提交标识换成这一次的，旧标识属于上一次尝试。
    assert_eq!(
        record.submission_id.as_deref(),
        Some(resumed.submission_id.as_str()),
        "the resumed submission replaces the previous one"
    );
}

#[tokio::test]
async fn a_resumed_run_that_fails_reports_and_records_the_failure() {
    let harness = Harness::new();
    let plan = dispatch_and_register(&harness, "say hi").await;
    fail_with_type(&harness, &plan, "rate_limit", "too many requests").await;

    // 续命的那次运行执行了但失败：台账与返回值都必须是 Failed，而不是沿用成功或旧分类。
    harness
        .runtime
        .script_run_outcome(LoopOutcome::Failed, None, Vec::new(), default_usage());
    let resumed = harness
        .recovery()
        .resume_stopped(&parent(), &plan.agent_id, "continue the review")
        .await
        .expect("a failed run is still a settled resume");

    assert_eq!(resumed.status, SubagentStatus::Failed);
    let record = harness
        .gate()
        .record(&plan.agent_id)
        .expect("the record is still there");
    assert_eq!(record.status, SubagentStatus::Failed);
    assert_eq!(record.error_type.as_deref(), Some("run_failed"));
    assert!(record.summary.is_none());
    assert!(record.terminal_at.is_some());
}

#[tokio::test]
async fn one_failed_recovery_does_not_stop_the_next_candidate() {
    let harness = Harness::new();
    let first = dispatch_and_register(&harness, "say hi").await;
    let second = dispatch_and_register(&harness, "say hi again").await;
    fail_with_type(&harness, &first, "rate_limit", "too many requests").await;
    fail_with_type(&harness, &second, "api_error", "upstream timeout").await;

    let recovery = harness.recovery();
    let candidates = recovery
        .candidates(&first.parent_session_id)
        .await
        .expect("candidates of the parent session");
    assert_eq!(candidates.len(), 2);
    assert!(
        candidates
            .iter()
            .all(|candidate| candidate.status == RecoveryCandidateStatus::RecommendedRetry),
        "nothing succeeded after these failures, so both are recommended"
    );

    // 第一次续命的提交被运行时拒绝（一次性脚本），第二次照常成功。
    harness.runtime.fail_run(AgentError::NotFound);
    let batch = recovery
        .batch_recover(
            &first.parent_session_id,
            &[first.agent_id.clone(), second.agent_id.clone()],
        )
        .await
        .expect("a single failure does not abort the batch");

    assert!(batch.rejected_agent_ids.is_empty());
    assert_eq!(batch.attempts.len(), 2);
    assert!(!batch.attempts[0].success);
    assert_eq!(batch.attempts[0].error.as_deref(), Some("runtime"));
    assert!(batch.attempts[1].success);
    assert!(batch.attempts[1].error.is_none());

    // 失败的续命被结算回终态并重新分类：那一次运行没有开始，先前的上游分类被这次结论取代。
    let gate = harness.gate();
    let failed = gate.record(&first.agent_id).expect("a record");
    assert_eq!(failed.status, SubagentStatus::Failed);
    assert_eq!(failed.error_type.as_deref(), Some("start_failed"));
    assert!(failed.terminal_at.is_some());
    let resumed = gate.record(&second.agent_id).expect("a record");
    assert_eq!(resumed.status, SubagentStatus::Completed);
}

#[tokio::test]
async fn an_abort_failure_releases_the_claim_and_the_report_settles_the_run() {
    let harness = Harness::with_background(FakeTaskRuntime::available());
    // 让运行停在等待终态上：终止失败之后由用例放行，观察记录按报告结算。
    harness.runtime.hold_waits();
    let subagent = harness.coordinator();
    let DispatchResult::Background(background) = subagent
        .dispatch(background_input(), caller())
        .await
        .expect("the task runtime accepts the registration")
    else {
        panic!("an available task runtime returns the background result");
    };
    until(
        || harness.runtime.in_flight_waits() == 1,
        "the monitor is waiting for the terminal state",
    )
    .await;

    // abort 失败：终止没有成立，认领必须在返回错误之前回滚。
    harness.runtime.fail_abort(AgentError::WorkerFaulted);
    let error = subagent
        .terminate(&caller(), &background.agent_id)
        .await
        .expect_err("the abort failure is returned to the caller");
    assert_eq!(error.code(), "runtime");
    assert!(
        error.to_string().contains("agent.runtime.worker_faulted"),
        "the upstream error is preserved: {error}"
    );
    assert!(
        !harness
            .gate()
            .record(&background.agent_id)
            .expect("a record")
            .terminating,
        "the claim is rolled back when the termination never happened"
    );

    // 运行随后正常收场：按运行报告结算，任务恰好一次 `finish(Completed)`（不是虚构的 Terminated）。
    harness.runtime.release_waits();
    until(
        || {
            harness
                .gate()
                .record(&background.agent_id)
                .is_some_and(|record| record.status == SubagentStatus::Completed)
        },
        "the monitor settled the run from its report",
    )
    .await;

    let record = harness
        .results()
        .get_result(&parent(), &background.agent_id)
        .await
        .expect("a record");
    assert_eq!(record.status, SubagentStatus::Completed);
    assert_eq!(record.summary.as_deref(), Some("done"));
    let finishes = harness.tasks.finishes();
    assert_eq!(finishes.len(), 1, "the task is settled exactly once");
    assert_eq!(finishes[0].1.status, TaskTerminalStatus::Completed);
    assert!(
        harness.tasks.stop_calls().is_empty(),
        "the task was never stopped by the failed termination"
    );

    harness.activations().drain().await;
}

#[tokio::test]
async fn an_abort_failure_that_races_a_settled_claim_still_stops_the_task() {
    let harness = Harness::with_background(FakeTaskRuntime::available());
    // abort 先放行挂起的等待再返回错误：监控台账在认领之后、`stop` 之前从运行报告醒来，按认领
    // 把记录写成 `Terminated` 并跳过 `finish`。这是“失败的中断撞上抢先的认领结算”的时序。
    harness.runtime.hold_waits();
    harness.runtime.script_abort_settles_waits();
    let subagent = harness.coordinator();
    let DispatchResult::Background(background) = subagent
        .dispatch(background_input(), caller())
        .await
        .expect("the task runtime accepts the registration")
    else {
        panic!("an available task runtime returns the background result");
    };
    until(
        || harness.runtime.in_flight_waits() == 1,
        "the monitor is waiting for the terminal state",
    )
    .await;

    harness.runtime.fail_abort(AgentError::WorkerFaulted);
    let error = subagent
        .terminate(&caller(), &background.agent_id)
        .await
        .expect_err("the abort failure is returned to the caller");
    assert_eq!(error.code(), "runtime");

    // 认领先到让记录已经收场：回滚不会清掉终态，任务登记簿必须在这里补 `stop`。否则记录是
    // `Terminated`、登记簿却永远停在 `Running`，而且没有第二个结算方。
    let record = harness
        .gate()
        .record(&background.agent_id)
        .expect("a record");
    assert_eq!(record.status, SubagentStatus::Terminated);
    assert_eq!(record.summary.as_deref(), Some("terminated by caller"));
    assert!(
        record.terminating,
        "the claim that won the race is never rolled back"
    );
    assert_eq!(
        harness.tasks.stop_calls(),
        vec![(
            background
                .task_id
                .clone()
                .expect("a background result carries the registered task id"),
            CancelOrigin::Parent
        )],
        "the registry task is stopped even though abort failed"
    );
    assert!(
        harness.tasks.finishes().is_empty(),
        "the claimed termination is never settled through finish"
    );

    harness.activations().drain().await;
}

#[tokio::test]
async fn a_notify_failure_after_stop_keeps_the_termination_claim() {
    let harness = Harness::with_background(FakeTaskRuntime::available());
    harness.runtime.hold_waits();
    let subagent = harness.coordinator();
    let DispatchResult::Background(background) = subagent
        .dispatch(background_input(), caller())
        .await
        .expect("the task runtime accepts the registration")
    else {
        panic!("an available task runtime returns the background result");
    };
    until(
        || harness.runtime.in_flight_waits() == 1,
        "the monitor is waiting for the terminal state",
    )
    .await;

    // `stop` 之后的通知失败：终止已经落地，认领不得回滚。
    harness.script_notify_failure();
    let terminated = subagent
        .terminate(&caller(), &background.agent_id)
        .await
        .expect("the runtime interruption succeeded; only the notification failed");
    // 通知失败时终态还没写进记录，读回的是当前状态（仍非终态）。
    assert_eq!(terminated.status, SubagentStatus::Running);
    assert_eq!(
        harness.tasks.stop_calls().len(),
        1,
        "the task was stopped before the notification failed"
    );
    let record = harness
        .gate()
        .record(&background.agent_id)
        .expect("a record");
    assert!(
        record.terminating,
        "a failure after stop never releases the claim"
    );
    assert_eq!(
        record.status,
        SubagentStatus::Running,
        "nothing claimed a terminal yet"
    );

    // 运行报告随后到达：认领仍在，记录写 Terminated，任务不再 finish。
    harness.runtime.release_waits();
    until(
        || {
            harness
                .gate()
                .record(&background.agent_id)
                .is_some_and(|record| record.status == SubagentStatus::Terminated)
        },
        "the monitor settled the claimed termination",
    )
    .await;
    let record = harness
        .gate()
        .record(&background.agent_id)
        .expect("a record");
    assert_eq!(record.status, SubagentStatus::Terminated);
    assert_eq!(record.summary.as_deref(), Some("terminated by caller"));
    assert!(
        record.terminating,
        "the claim stays set on a termination that already stopped the task"
    );
    assert!(
        harness.tasks.finishes().is_empty(),
        "a claimed termination is never settled through finish"
    );

    harness.activations().drain().await;
}

#[tokio::test]
async fn the_background_ledger_settles_an_accepted_background_run() {
    let harness = Harness::with_background(FakeTaskRuntime::available());
    let subagent = harness.coordinator();
    let DispatchResult::Background(background) = subagent
        .dispatch(background_input(), caller())
        .await
        .expect("the task runtime accepts the registration")
    else {
        panic!("an available task runtime returns the background result");
    };

    // 受理之后由监控任务等终态：替身立即交付 `Completed("done")`，记录因此走到终态。
    // 记录先写、任务后结算，所以等待条件同时包含两者，避免在两半之间读到中间状态。
    until(
        || {
            harness
                .gate()
                .record(&background.agent_id)
                .is_some_and(|record| record.status == SubagentStatus::Completed)
                && !harness.tasks.finishes().is_empty()
        },
        "the monitor settled the background record and its task",
    )
    .await;

    let finishes = harness.tasks.finishes();
    assert_eq!(
        finishes.len(),
        1,
        "the monitor settles the task exactly once"
    );
    assert_eq!(
        finishes[0].0.task_id,
        background
            .task_id
            .clone()
            .expect("a background result carries the registered task id")
    );
    assert_eq!(finishes[0].1.status, TaskTerminalStatus::Completed);
    assert_eq!(finishes[0].1.summary.as_deref(), Some("done"));

    let record = harness
        .results()
        .get_result(&parent(), &background.agent_id)
        .await
        .expect("a record");
    assert_eq!(record.status, SubagentStatus::Completed);
    assert_eq!(record.summary.as_deref(), Some("done"));
    assert!(record.terminal_at.is_some());

    harness.activations().drain().await;
}

#[tokio::test]
async fn the_background_ledger_settles_an_accepted_inherited_run() {
    let harness = Harness::with_background(FakeTaskRuntime::available());
    let subagent = harness.coordinator();
    let DispatchResult::Inherited(inherited) = subagent
        .dispatch(inherit_input(), caller())
        .await
        .expect("the fake session forks the parent")
    else {
        panic!("an inherited dispatch returns the inherited variant");
    };

    // 派发记录与运行落在**同一个**标识上：契约要求 `InheritedResult::agent_id` 等于子会话，
    // 记录键也必须是它，否则终止/查询/恢复会去找一个不存在的会话。
    let listed = harness
        .results()
        .list(&caller().session_id)
        .await
        .expect("a list of the parent session");
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0].agent_id, inherited.agent_id,
        "the forked session is the key of the dispatch record"
    );
    let recorded = inherited.agent_id.clone();
    // 记录先写、任务后结算：等待两者都到位，避免在两半之间读到中间状态。
    until(
        || {
            harness
                .gate()
                .record(&recorded)
                .is_some_and(|record| record.status == SubagentStatus::Completed)
                && !harness.tasks.finishes().is_empty()
        },
        "the monitor settled the inherited record and its task",
    )
    .await;

    let finishes = harness.tasks.finishes();
    assert_eq!(
        finishes.len(),
        1,
        "the monitor settles the task exactly once"
    );
    assert_eq!(
        finishes[0].0.task_id,
        inherited
            .task_id
            .clone()
            .expect("an inherited result carries the registered task id")
    );
    assert_eq!(finishes[0].1.status, TaskTerminalStatus::Completed);
    assert_eq!(finishes[0].1.summary.as_deref(), Some("done"));

    // 监控任务等待的是**分叉出来的子会话**：写成父会话时提交标识仍对得上，只有会话参数会错。
    let waits = harness.runtime.wait_requests();
    assert_eq!(waits.len(), 1);
    assert_eq!(
        waits[0].0,
        SessionId::from(inherited.agent_id.as_str()),
        "the monitor waits on the forked child session"
    );
    assert_ne!(waits[0].0, caller().session_id);

    let record = harness
        .results()
        .get_result(&parent(), &recorded)
        .await
        .expect("a record");
    assert_eq!(record.status, SubagentStatus::Completed);
    assert_eq!(record.summary.as_deref(), Some("done"));
    assert!(record.terminal_at.is_some());

    harness.activations().drain().await;
}

#[tokio::test]
async fn an_inherited_subagent_is_queried_and_terminated_by_the_id_the_agent_tool_returns() {
    // 回归：记录曾经按分叉前铸造的计划标识登记，而 `Agent` 工具返回的是子会话标识。按返回的
    // 标识查询与终止因此会落到一个不存在的记录/会话上（`AgentNotFound` 或 abort 一个空会话）。
    let harness = Harness::with_background(FakeTaskRuntime::available());
    // 让运行停在等待终态上：记录在受理后保持 `Running`，查询与终止都发生在运行期间。
    harness.runtime.hold_waits();
    let subagent = harness.coordinator();
    let DispatchResult::Inherited(inherited) = subagent
        .dispatch(inherit_input(), caller())
        .await
        .expect("the fake session forks the parent")
    else {
        panic!("an inherited dispatch returns the inherited variant");
    };

    // 按 `Agent` 工具返回的标识查询：记录存在、标识一致、任务编号已回填。
    let result = subagent
        .get_subagent_result(&parent(), &inherited.agent_id)
        .await
        .expect("the returned agent id addresses the dispatch record");
    assert_eq!(result.agent_id, inherited.agent_id);
    assert_eq!(
        result.task_id.as_ref().map(|task_id| task_id.as_str()),
        inherited.task_id.as_ref().map(|task_id| task_id.as_str())
    );
    assert_eq!(result.status, SubagentStatus::Running);
    assert!(
        result.terminal_at.is_none(),
        "the accepted run is still in flight"
    );

    // 批量等待同样按这个标识取快照。
    let waited = subagent
        .wait_subagents(
            &parent(),
            std::slice::from_ref(&inherited.agent_id),
            Some(Duration::from_millis(50)),
        )
        .await
        .expect("the returned agent id is known to the ledger");
    assert_eq!(waited.len(), 1);
    assert_eq!(waited[0].agent_id, inherited.agent_id);

    // 同一父会话名下只有这一条记录：计划标识没有留下第二份。
    let listed = subagent
        .list_subagents(&caller().session_id)
        .await
        .expect("a list of the parent session");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].agent_id, inherited.agent_id);

    // 按返回的标识终止：中断与释放都作用在分叉出来的子会话上，任务也按编号停止。
    let terminated = subagent
        .terminate(&caller(), &inherited.agent_id)
        .await
        .expect("the returned agent id may be terminated by its dispatcher");
    assert_eq!(terminated.agent_id, inherited.agent_id);
    assert_eq!(terminated.status, SubagentStatus::Terminated);
    assert!(terminated.aborted && terminated.disposed);

    let child_session = SessionId::from(inherited.agent_id.as_str());
    assert_eq!(
        harness.runtime.aborts(),
        vec![child_session.clone()],
        "the abort targets the forked child session"
    );
    assert_eq!(
        harness.runtime.disposes(),
        vec![child_session],
        "the dispose targets the forked child session"
    );
    assert_eq!(
        harness.tasks.stop_calls(),
        vec![(
            inherited
                .task_id
                .clone()
                .expect("an inherited result carries the registered task id"),
            CancelOrigin::Parent
        )],
        "the registered task is stopped by the termination path"
    );

    let settled = subagent
        .get_subagent_result(&parent(), &inherited.agent_id)
        .await
        .expect("the terminated record is still queryable");
    assert_eq!(settled.status, SubagentStatus::Terminated);
    assert_eq!(
        settled.summary.as_deref(),
        Some("terminated by caller"),
        "the record carries the termination summary"
    );

    let ledger = harness.activations();
    ledger.cancel_all();
    ledger.drain().await;
}

#[tokio::test]
async fn an_inherited_dispatch_forks_the_parent_session_with_the_clone_options() {
    let harness = Harness::with_background(FakeTaskRuntime::available());
    let subagent = harness.coordinator();
    let DispatchResult::Inherited(inherited) = subagent
        .dispatch(inherit_input(), caller())
        .await
        .expect("the fake session forks the parent")
    else {
        panic!("an inherited dispatch returns the inherited variant");
    };

    // 分叉请求的形状：源是调用方会话、clone 形态、`agent_id` 给出即子代理形态
    // （计划标识由派发层铸造，这里只断言它非空）。
    let calls = harness.session.fork_calls();
    assert_eq!(calls.len(), 1, "the parent is forked exactly once");
    assert_eq!(calls[0].0, caller().session_id);
    assert_eq!(calls[0].1.mode, ForkMode::Clone);
    assert!(
        calls[0].1.agent_id.is_some(),
        "继承型子代理必须给出子代理标识：{calls:?}"
    );
    assert_eq!(calls[0].1.at_anchor, None);
    assert_eq!(calls[0].1.custom_title, None);
    assert_eq!(calls[0].1.full, None);
    // 结果里的代理身份就是分叉出来的子会话；工作区隔离不在本任务范围内。
    assert_eq!(inherited.agent_id, AgentId::from("forked-session"));
    assert_eq!(inherited.workspace_path, None);
    assert_eq!(inherited.workspace_branch, None);
    // 任务登记与后台形态同形：一次受理一次登记。
    assert_eq!(harness.tasks.register_count(), 1);

    harness.activations().drain().await;
}

#[tokio::test]
async fn an_inherited_dispatch_from_a_non_interactive_session_is_refused_before_forking() {
    // headless/SDK/cron 父级没有审批应答方：继承型必须在分叉之前拒绝，不留孤儿会话。
    let harness = Harness::with_background(FakeTaskRuntime::available());
    harness.runtime.script_interactive(false);

    let error = harness
        .coordinator()
        .dispatch(inherit_input(), caller())
        .await
        .expect_err("a non-interactive parent cannot inherit its context");

    assert_eq!(error, SubagentError::InheritForkNotInteractive);
    assert_eq!(error.code(), "inherit_fork_not_interactive");
    assert!(
        harness.session.fork_calls().is_empty(),
        "the session is never forked for a non-interactive parent"
    );
    assert_eq!(harness.tasks.register_count(), 0);
    assert!(harness.runtime.requests().is_empty());
}

#[tokio::test]
async fn an_inherited_dispatch_rejects_a_mismatched_fork_parent_without_registering() {
    let harness = Harness::with_background(FakeTaskRuntime::available());
    harness.session.script_fork_result(Ok(ForkOutcome {
        session_id: SessionId::from("forked-session"),
        mode: ForkMode::Clone,
        path: Some(std::path::PathBuf::from("forked-session.jsonl")),
        parent_session_id: SessionId::from("another-session"),
        copied_records: 5,
    }));

    let error = harness
        .coordinator()
        .dispatch(inherit_input(), caller())
        .await
        .expect_err("a mismatched parent link is an implementation violation");

    assert_eq!(
        error,
        SubagentError::Internal {
            detail:
                "the session fork reported a parent session that differs from the requested one"
                    .to_owned(),
        }
    );
    assert_eq!(
        harness.session.fork_calls().len(),
        1,
        "the fork happened before the link was validated"
    );
    assert_eq!(harness.tasks.register_count(), 0);
    assert!(
        harness.runtime.requests().is_empty(),
        "no run is submitted on a session the implementation does not vouch for"
    );
}
