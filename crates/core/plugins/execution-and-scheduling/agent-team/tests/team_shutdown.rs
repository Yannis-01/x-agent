//! 关闭协商与强制终止的契约级行为：关闭请求的投递顺序与幂等、关闭拒绝的回写、终止的固定顺序、
//! 三处收敛的独立性与失败返回。
//!
//! 用例走真实的协调器、真实的档案层/邮箱层/身份层（临时目录上的真实字节），只把运行时、会话与
//! 任务运行时换成替身（见 `tests/support/shutdown.rs`）。因此"关闭请求落在成员的邮箱分片里"、
//! "成员从名册里消失"、"指针按会话删掉"这些断言拿到的是真实答案；调用顺序由替身共享的
//! [`CallLog`](support::fake_services::CallLog) 记录。

mod support;

use agent_team_contracts::AgentTeamError;
use agent_team_contracts::team::{MemberOperationStatus, MemberStatus, StructuredMessage};
use context_management_contracts::session::session_worktree::WorktreeExitAction;
use core_contracts::SessionId;
use fs_contracts::FsErrorCode;
use subagent_contracts::ports::{CancelOrigin, TaskId};
use support::shutdown::{
    LEADER_MAILBOX, MEMBER, MEMBER_SESSION, MEMBER_TASK, ShutdownHarness, TEAM,
};

/// 成员的归属指针是否还在会话元数据里。
fn has_membership_pointer(harness: &ShutdownHarness) -> bool {
    harness
        .team_meta()
        .keys(&ShutdownHarness::member_session())
        .iter()
        .any(|(_, name)| name == "membership")
}

#[tokio::test]
async fn a_negotiated_close_writes_one_close_request_and_marks_the_member() {
    let harness = ShutdownHarness::new();
    harness.seed().await;
    let coordinator = harness.coordinator();

    let result = coordinator
        .request_shutdown(TEAM, MEMBER)
        .await
        .expect("a running member accepts a close request");

    assert_eq!(result.team_name, TEAM);
    assert_eq!(result.member_name, MEMBER);
    assert_eq!(result.status, MemberOperationStatus::ShutdownRequested);

    let mailbox = harness.member_mailbox().await;
    assert_eq!(mailbox.len(), 1, "exactly one close request is delivered");
    let entry = &mailbox[0];
    assert_eq!(entry.sender, "leader");
    assert_eq!(entry.recipient, MEMBER);
    assert!(
        entry.body.is_none(),
        "protocol messages carry no plain body"
    );
    let Some(StructuredMessage::CloseRequest {
        request_id,
        expires_at,
    }) = entry.structured.as_ref()
    else {
        panic!("the mailbox entry is a close request: {entry:?}");
    };
    assert!(expires_at.is_none(), "the close request does not expire");
    assert_eq!(
        entry.request_id.as_deref(),
        Some(request_id.as_str()),
        "the entry-level request id answers the message it carries"
    );
    assert_eq!(
        harness
            .manifest_member(MEMBER)
            .await
            .expect("the member is still on the roster")
            .status,
        MemberStatus::ShutdownRequested
    );
}

#[tokio::test]
async fn an_idle_member_can_be_asked_to_close() {
    let harness = ShutdownHarness::new();
    let mut member = harness.member();
    member.status = MemberStatus::Idle;
    harness.seed_member(member).await;
    let coordinator = harness.coordinator();

    let result = coordinator
        .request_shutdown(TEAM, MEMBER)
        .await
        .expect("an idle member can be asked to close");

    assert_eq!(result.status, MemberOperationStatus::ShutdownRequested);
    assert_eq!(
        harness.manifest_member(MEMBER).await.unwrap().status,
        MemberStatus::ShutdownRequested
    );
    assert_eq!(
        harness.member_mailbox().await.len(),
        1,
        "the idle member receives one close request"
    );
}

#[tokio::test]
async fn accepting_a_close_request_terminates_with_normal_exit() {
    let harness = ShutdownHarness::new();
    harness.seed().await;
    let coordinator = harness.coordinator();
    coordinator
        .request_shutdown(TEAM, MEMBER)
        .await
        .expect("the close request is registered");

    let result = coordinator
        .handle_close_accept(TEAM, MEMBER)
        .await
        .expect("an idle member accepts the close");

    assert_eq!(result.status, MemberOperationStatus::Terminated);
    assert!(
        harness.manifest_member(MEMBER).await.is_none(),
        "the accepted member leaves the roster"
    );
}

#[tokio::test]
async fn a_second_close_request_is_idempotent() {
    let harness = ShutdownHarness::new();
    harness.seed().await;
    let coordinator = harness.coordinator();
    coordinator
        .request_shutdown(TEAM, MEMBER)
        .await
        .expect("the first close request is delivered");

    let again = coordinator
        .request_shutdown(TEAM, MEMBER)
        .await
        .expect("a member that already asked to shut down is not an error");

    assert_eq!(again.status, MemberOperationStatus::ShutdownRequested);
    assert_eq!(
        harness.member_mailbox().await.len(),
        1,
        "a member that is not running gets no second close request"
    );
}

#[tokio::test]
async fn a_failed_roster_write_sends_no_close_request() {
    let harness = ShutdownHarness::new();
    harness.seed().await;
    // 名册写入持续失败：状态无法落盘，因此也不能投递关闭请求。
    harness.fs().fail_writes(FsErrorCode::IoError);

    let error = harness
        .coordinator()
        .request_shutdown(TEAM, MEMBER)
        .await
        .expect_err("a roster that cannot be written does not accept the close request");

    assert!(
        matches!(error, AgentTeamError::Archive { .. }),
        "the archive failure is reported as-is: {error:?}"
    );
    assert!(
        harness.member_mailbox().await.is_empty(),
        "no close request is sent before the roster is persisted"
    );
    assert_eq!(
        harness
            .manifest_member(MEMBER)
            .await
            .expect("the member is still on the roster")
            .status,
        MemberStatus::Running,
        "a failed roster write leaves the member running"
    );

    // 重试：名册仍可写之后，恰好投递一条关闭请求。
    harness.fs().clear_writes();
    let result = harness
        .coordinator()
        .request_shutdown(TEAM, MEMBER)
        .await
        .expect("the retry registers the close request");

    assert_eq!(result.status, MemberOperationStatus::ShutdownRequested);
    assert_eq!(
        harness.member_mailbox().await.len(),
        1,
        "the retry appends exactly one close request"
    );
}

#[tokio::test]
async fn a_failed_close_request_leaves_the_roster_shutdown_requested() {
    let harness = ShutdownHarness::new();
    harness.seed().await;
    // 成员邮箱目录的位置被同名文件占住：投递在“建目录”这一步失败。
    harness.block_member_mailbox();

    let error = harness
        .coordinator()
        .request_shutdown(TEAM, MEMBER)
        .await
        .expect_err("an unwritable mailbox fails the delivery");

    assert!(
        matches!(error, AgentTeamError::MailboxWriteFailed { .. }),
        "the mailbox failure is reported as-is: {error:?}"
    );
    assert_eq!(
        harness
            .manifest_member(MEMBER)
            .await
            .expect("the member is still on the roster")
            .status,
        MemberStatus::ShutdownRequested,
        "the roster was already persisted before the delivery"
    );

    // 成员没有被通知：修好邮箱之后重试仍然不会再投递，只幂等返回当前状态。
    harness.unblock_member_mailbox();
    let again = harness
        .coordinator()
        .request_shutdown(TEAM, MEMBER)
        .await
        .expect("a member already marked for shutdown is not an error");

    assert_eq!(again.status, MemberOperationStatus::ShutdownRequested);
    assert!(
        harness.member_mailbox().await.is_empty(),
        "the member was not notified and the follow-up appends nothing"
    );
}

#[tokio::test]
async fn a_close_rejection_restores_the_running_status_and_notifies_the_leader() {
    let harness = ShutdownHarness::new();
    harness.seed().await;
    let coordinator = harness.coordinator();
    coordinator
        .request_shutdown(TEAM, MEMBER)
        .await
        .expect("the close request is registered");

    let result = coordinator
        .handle_close_rejection(TEAM, MEMBER, "request-42", "still reviewing the diff")
        .await
        .expect("a rejection with a reason is accepted");

    assert_eq!(result.team_name, TEAM);
    assert_eq!(result.member_name, MEMBER);
    assert_eq!(
        result.status,
        MemberOperationStatus::Running,
        "a rejected close returns the member to running"
    );
    assert_eq!(
        harness
            .manifest_member(MEMBER)
            .await
            .expect("the member is still on the roster")
            .status,
        MemberStatus::Running
    );

    let mailbox = harness.leader_mailbox().await;
    assert_eq!(
        mailbox.len(),
        1,
        "exactly one rejection notice reaches the leader"
    );
    let entry = &mailbox[0];
    assert_eq!(entry.sender, MEMBER);
    assert_eq!(entry.recipient, LEADER_MAILBOX);
    assert_eq!(
        entry.request_id.as_deref(),
        Some("request-42"),
        "the close request identifier is preserved for correlation"
    );
    assert!(
        entry.structured.is_none(),
        "the rejection is a plain text message"
    );
    let body = entry.body.as_deref().expect("the rejection carries a body");
    assert!(
        body.starts_with("The member rejected the close request:"),
        "the body has the fixed prefix: {body}"
    );
    assert!(body.contains("still reviewing the diff"));

    // 幂等：成员已经回到 `Running`，重复拒绝不再写第二条通知。
    let again = coordinator
        .handle_close_rejection(TEAM, MEMBER, "request-42", "still reviewing the diff")
        .await
        .expect("a repeated rejection is idempotent");

    assert_eq!(again.status, MemberOperationStatus::Running);
    assert_eq!(
        harness.leader_mailbox().await.len(),
        1,
        "a member that is not shutting down has no rejection to report"
    );
}

#[tokio::test]
async fn a_close_rejection_without_a_reason_is_rejected() {
    let harness = ShutdownHarness::new();
    harness.seed().await;
    let coordinator = harness.coordinator();
    coordinator
        .request_shutdown(TEAM, MEMBER)
        .await
        .expect("the close request is registered");

    let error = coordinator
        .handle_close_rejection(TEAM, MEMBER, "request-42", "   ")
        .await
        .expect_err("a rejection without a reason cannot be acted on");

    assert!(
        matches!(error, AgentTeamError::MissingField { ref field } if field == "reason"),
        "{error:?}"
    );
    assert_eq!(
        harness
            .manifest_member(MEMBER)
            .await
            .expect("the member is still on the roster")
            .status,
        MemberStatus::ShutdownRequested,
        "an invalid rejection leaves the shutdown request in place"
    );
    assert!(
        harness.leader_mailbox().await.is_empty(),
        "an invalid rejection writes no notice"
    );
}

#[tokio::test]
async fn a_rejection_outside_a_close_request_is_idempotent() {
    let harness = ShutdownHarness::new();
    harness.seed().await;

    let result = harness
        .coordinator()
        .handle_close_rejection(TEAM, MEMBER, "request-42", "no need to close")
        .await
        .expect("a running member has no close request to reject");

    assert_eq!(result.status, MemberOperationStatus::Running);
    assert_eq!(
        harness
            .manifest_member(MEMBER)
            .await
            .expect("the member is still on the roster")
            .status,
        MemberStatus::Running
    );
    assert!(
        harness.leader_mailbox().await.is_empty(),
        "no rejection notice is written without a pending close request"
    );
}

#[tokio::test]
async fn an_absent_member_is_terminated_even_after_the_generation_exited() {
    let harness = ShutdownHarness::new();
    harness.seed().await;
    harness.signal().cancel();

    let absent = harness
        .coordinator()
        .terminate(TEAM, "ghost")
        .await
        .expect("an absent member is terminated regardless of the generation");

    assert_eq!(
        absent.status,
        MemberOperationStatus::Terminated,
        "the idempotent probe runs before the generation check"
    );

    let error = harness
        .coordinator()
        .terminate(TEAM, MEMBER)
        .await
        .expect_err("a listed member is refused once the generation exited");

    assert!(matches!(error, AgentTeamError::Cancelled), "{error:?}");
}

#[tokio::test]
async fn a_forced_termination_cancels_then_aborts_then_disposes_then_stops() {
    let harness = ShutdownHarness::new();
    let worktree_exits = harness.set_worktree();
    harness
        .seed_member(harness.member_with_task(Some(TaskId::new(MEMBER_TASK))))
        .await;
    // 一个在途轮次：终止的第一步必须把它取消掉。
    harness.spawn_round();
    assert_eq!(harness.rounds(MEMBER), 1);

    let result = harness
        .coordinator()
        .terminate(TEAM, MEMBER)
        .await
        .expect("the termination succeeds");

    assert_eq!(result.status, MemberOperationStatus::Terminated);
    assert!(
        harness.manifest_member(MEMBER).await.is_none(),
        "the terminated member is removed from the roster"
    );
    assert!(
        !has_membership_pointer(&harness),
        "the terminated member keeps no membership pointer"
    );
    assert_eq!(
        harness.session.closed_sessions(),
        vec![SessionId::from(MEMBER_SESSION)],
        "the terminated member session is closed"
    );
    assert_eq!(
        *worktree_exits.lock().unwrap(),
        vec![(SessionId::from(MEMBER_SESSION), WorktreeExitAction::Remove)],
        "the member worktree is removed before the session is closed"
    );
    harness.wait_rounds(MEMBER, 0).await;
    assert_eq!(
        harness.rounds(MEMBER),
        0,
        "the in-flight round is cancelled"
    );

    // 顺序：取消（台账）→ abort → dispose → stop。前两步与 stop 由共享记录串起来。
    assert_eq!(
        harness.runtime.aborts(),
        vec![ShutdownHarness::member_session()],
        "the member session is aborted exactly once"
    );
    assert_eq!(
        harness.runtime.disposes(),
        vec![ShutdownHarness::member_session()],
        "the member instance is disposed exactly once"
    );
    assert_eq!(
        harness.tasks.stop_calls(),
        vec![(TaskId::new(MEMBER_TASK), CancelOrigin::Parent)],
        "the member task is stopped once, from the parent"
    );
    assert_eq!(
        harness.log.events(),
        ["abort", "dispose", "stop"],
        "abort precedes dispose, and the task stop happens after the runtime calls"
    );
}

#[tokio::test]
async fn terminating_an_off_roster_member_is_idempotent() {
    let harness = ShutdownHarness::new();
    harness.seed().await;

    let result = harness
        .coordinator()
        .terminate(TEAM, "ghost")
        .await
        .expect("a member that is not on the roster is already terminated");

    assert_eq!(result.status, MemberOperationStatus::Terminated);
    assert!(
        harness.runtime.aborts().is_empty(),
        "an off-roster member triggers no runtime call"
    );
    assert!(harness.runtime.disposes().is_empty());
    assert!(harness.tasks.stop_calls().is_empty());
    assert!(
        harness.log.events().is_empty(),
        "no runtime or task call happens for an already terminated member"
    );
}

#[tokio::test]
async fn a_terminated_member_is_terminated_again_without_runtime_calls() {
    let harness = ShutdownHarness::new();
    harness.seed().await;
    let coordinator = harness.coordinator();
    coordinator
        .terminate(TEAM, MEMBER)
        .await
        .expect("the first termination succeeds");
    let calls = harness.log.events().len();

    let again = coordinator
        .terminate(TEAM, MEMBER)
        .await
        .expect("terminating an absent member is idempotent");

    assert_eq!(again.status, MemberOperationStatus::Terminated);
    assert_eq!(
        harness.log.events().len(),
        calls,
        "the repeated termination makes no additional runtime calls"
    );
}

#[tokio::test]
async fn a_failed_roster_write_keeps_the_member_and_reports_its_status() {
    let harness = ShutdownHarness::new();
    harness.seed().await;
    // 名册写入持续失败：收敛的名册一项无法确认。
    harness.fs().fail_writes(FsErrorCode::IoError);

    let report = harness.coordinator().converge(TEAM, MEMBER).await;

    assert!(!report.roster, "the roster step reports the failure");
    assert!(
        report.pointer,
        "a failed roster write does not block the pointer step"
    );
    assert!(report.task, "a member without a task id needs no task stop");
    assert_eq!(
        harness
            .manifest_member(MEMBER)
            .await
            .expect("the member is still on the roster")
            .status,
        MemberStatus::Running
    );

    let result = harness
        .coordinator()
        .terminate(TEAM, MEMBER)
        .await
        .expect("the runtime steps still run");

    assert_eq!(
        result.status,
        MemberOperationStatus::Running,
        "a roster that did not converge must not be reported as terminated"
    );
}

#[tokio::test]
async fn convergence_reports_each_of_the_three_places_independently() {
    let harness = ShutdownHarness::new();
    harness
        .seed_member(harness.member_with_task(Some(TaskId::new(MEMBER_TASK))))
        .await;
    // 指针删不掉：名册与任务两项仍必须各自成功。
    harness.team_meta().script_delete_failure();

    let report = harness.coordinator().converge(TEAM, MEMBER).await;

    assert!(report.roster, "the roster step succeeds");
    assert!(!report.pointer, "the pointer step reports its own failure");
    assert!(report.task, "the task step is independent of the pointer");
    assert!(
        harness.manifest_member(MEMBER).await.is_none(),
        "the roster converged although the pointer step failed"
    );
    assert!(
        has_membership_pointer(&harness),
        "the pointer is still there because its deletion failed"
    );
    assert_eq!(
        harness.tasks.stop_calls(),
        vec![(TaskId::new(MEMBER_TASK), CancelOrigin::Parent)],
        "the task was still requested to stop"
    );
}

#[tokio::test]
async fn the_task_step_fails_when_the_task_runtime_is_absent() {
    let harness = ShutdownHarness::with_tasks(support::fake_services::FakeTaskRuntime::disabled());
    harness
        .seed_member(harness.member_with_task(Some(TaskId::new(MEMBER_TASK))))
        .await;

    let report = harness.coordinator().converge(TEAM, MEMBER).await;

    assert!(report.roster, "the roster step is independent of the port");
    assert!(report.pointer);
    assert!(
        !report.task,
        "an absent task runtime cannot confirm the task is terminal"
    );
    assert!(
        harness.tasks.stop_calls().is_empty(),
        "no stop is requested when the port is unavailable"
    );
}

#[tokio::test]
async fn a_missing_team_or_member_is_a_structured_error() {
    let harness = ShutdownHarness::new();
    harness.seed().await;
    let coordinator = harness.coordinator();

    let missing_team = coordinator
        .request_shutdown("ghost-team", MEMBER)
        .await
        .expect_err("an unknown team has no members to close");
    assert!(
        matches!(missing_team, AgentTeamError::TeamNotFound { ref team_name }
            if team_name == "ghost-team"),
        "{missing_team:?}"
    );

    let missing_member = coordinator
        .request_shutdown(TEAM, "ghost")
        .await
        .expect_err("an unknown member cannot be closed");
    assert!(
        matches!(missing_member, AgentTeamError::MemberNotFound { ref member_name, .. }
            if member_name == "ghost"),
        "{missing_member:?}"
    );

    let missing_rejection = coordinator
        .handle_close_rejection(TEAM, "ghost", "request-42", "no need")
        .await
        .expect_err("an unknown member cannot reject a close request");
    assert!(
        matches!(missing_rejection, AgentTeamError::MemberNotFound { ref member_name, .. }
            if member_name == "ghost"),
        "{missing_rejection:?}"
    );
}

#[tokio::test]
async fn a_cancelled_generation_refuses_new_shutdown_requests() {
    let harness = ShutdownHarness::new();
    harness.seed().await;
    harness.signal().cancel();

    let error = harness
        .coordinator()
        .request_shutdown(TEAM, MEMBER)
        .await
        .expect_err("a generation that already exited accepts no new close request");

    assert!(
        matches!(error, agent_team_contracts::AgentTeamError::Cancelled),
        "{error:?}"
    );
    assert!(
        harness.member_mailbox().await.is_empty(),
        "no close request is written for a rejected operation"
    );
}
