//! 协调器的端到端行为，以及结果层与恢复层的行为：派发 → 登记台账 → 终态通知 →
//! 查询/列表/批量等待 → 终止 → 续命恢复。
//!
//! 上游服务用 `tests/support` 里的内存替身；断言落在“替身记录了什么”与“返回值投影成什么”上，
//! 不依赖实现内部结构。前半部分是协调器（Task 15）的链路：定义解析、门控、执行与台账由它自己
//! 串起来；后半部分继续用结果层与恢复层的公开入口固定它们各自的契约。

mod support;

use std::sync::Arc;
use std::time::Duration;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::ports::CancelOrigin;
use agent_coordination_contracts::subagent::{
    CallerContext, DispatchResult, RecoveryCandidateStatus, Subagent, SubagentStatus,
    TerminateResult,
};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, AgentId as RuntimeAgentId, AgentOptions, LoopOutcome, Prompt,
};
use core_contracts::{AgentId, SessionId};
use support::fake_services::{FakeTaskRuntime, default_usage};
use support::harness::{Harness, background_input, caller, input};

use codeagent_plugin_agent_coordination::subagent::recovery::SubagentRecovery;
use codeagent_plugin_agent_coordination::subagent::result::{RESULT_MAX_CHARS, SubagentResults};
use codeagent_plugin_agent_coordination::subagent::types::DispatchPlan;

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
        .get_result(&sync.agent_id)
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
        .get_result(&listed[0].agent_id)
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
        .get_result(&listed[0].agent_id)
        .await
        .expect("a record");
    assert_eq!(record.status, SubagentStatus::Terminated);
    assert_eq!(record.error_type.as_deref(), Some("cancelled"));
    assert!(record.terminal_at.is_some());
}

#[tokio::test]
async fn a_background_dispatch_is_recorded_as_running() {
    let harness = Harness::with_background(FakeTaskRuntime::available());
    let subagent = harness.coordinator();

    let DispatchResult::Background(background) = subagent
        .dispatch(background_input(), caller())
        .await
        .expect("the task runtime accepts the registration")
    else {
        panic!("an available task runtime returns the background result");
    };

    // 裁决 51：受理即 `Running`，查询与列表都不会把正在跑的后台子代理报成“还没开始”。
    let record = harness
        .results()
        .get_result(&background.agent_id)
        .await
        .expect("a record");
    assert_eq!(record.status, SubagentStatus::Running);
    assert_eq!(
        record.task_id.as_ref().map(|task_id| task_id.as_str()),
        Some(background.task_id.as_str()),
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
        AgentCoordinationError::AgentNotFound {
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
        AgentCoordinationError::NotOwner {
            agent_id: background.agent_id.to_string(),
        }
    );

    // 归属拒绝先于任何运行时动作：子代理不受影响，继续在自己的状态上运行。
    assert!(harness.runtime.aborts().is_empty());
    assert!(harness.runtime.disposes().is_empty());
    let record = harness
        .results()
        .get_result(&background.agent_id)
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
        AgentCoordinationError::NotOwner {
            agent_id: background.agent_id.to_string(),
        }
    );
    assert!(harness.runtime.aborts().is_empty());
}

#[tokio::test]
async fn terminating_a_live_agent_aborts_then_disposes_and_settles_the_ledger() {
    let harness = Harness::with_background(FakeTaskRuntime::available());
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
        vec![(background.task_id.clone(), CancelOrigin::Parent)]
    );

    let record = harness
        .results()
        .get_result(&background.agent_id)
        .await
        .expect("a record");
    assert_eq!(record.status, SubagentStatus::Terminated);
    assert_eq!(record.summary.as_deref(), Some("terminated by caller"));
    assert!(record.terminal_at.is_some());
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
        .get_result(&sync.agent_id)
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
            std::slice::from_ref(&from_a.agent_id),
            Some(Duration::from_millis(50)),
        )
        .await
        .expect("a snapshot of the asked agent");
    assert_eq!(waited.len(), 1);
    assert_eq!(waited[0].agent_id, from_a.agent_id);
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
                .resume_stopped(&agent_id, "continue the review")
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
        .resume_stopped(&plan.agent_id, "continue again")
        .await
        .expect_err("a running agent cannot be resumed twice");
    assert_eq!(
        error,
        AgentCoordinationError::Internal {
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

    let pending = results.get_result(&plan.agent_id).await.expect("a result");
    assert_eq!(pending.status, SubagentStatus::Pending);
    assert!(pending.terminal_at.is_none());

    results
        .notify_terminal(&plan.agent_id, SubagentStatus::Completed, Some("done"))
        .await
        .expect("the terminal state is stored");

    let result = results.get_result(&plan.agent_id).await.expect("a result");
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
        .get_result(&plan.agent_id)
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
        .resume_stopped(&plan.agent_id, "continue the review")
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
        system_prompt: plan.system_prompt.clone(),
        extras: Default::default(),
        tool_policy: plan.tool_policy.clone(),
        model: plan.model.clone(),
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
        .resume_stopped(&plan.agent_id, "continue the review")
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
