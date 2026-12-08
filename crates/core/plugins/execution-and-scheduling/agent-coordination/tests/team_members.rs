//! 成员台账与生命周期层的契约级行为：后台轮次的受理与结算、idle 汇报、leader 唤醒、取消与关闭、
//! 状态迁移与失败映射。
//!
//! 用例走真实的生命周期层、真实的档案层/邮箱层/身份层（临时目录上的真实字节），只把运行时与会话
//! 换成替身（见 `tests/support/member.rs`）。因此"结算写进了档案"、"汇报落在 leader 的邮箱分片
//! 里"、"指针按会话存"这些断言拿到的是真实答案，而不是内存里的一份影子。

mod support;

use std::time::Duration;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::team::{
    CompletionStatus, IdleReason, MemberStatus, StructuredMessage,
};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, LoopOutcome, VisibilityStatus,
};
use codeagent_plugin_agent_coordination::subagent::WAKEUP_SUMMARY_MAX_CHARS;
use codeagent_plugin_agent_coordination::team::MemberLifecycle;
use context_management_contracts::context::PermissionMode;
use core_contracts::SessionId;
use support::member::{
    LEADER_AGENT, LEADER_SESSION, MEMBER, MEMBER_COLOR, MEMBER_SESSION, MemberHarness,
    SECOND_MEMBER, TEAM,
};

/// 一次受理的上限：`spawn` 是"提交"而不是"执行"，挂住终态等待时它也必须立刻返回；超时说明它
/// 退化成同步执行了。
const SPAWN_TIMEOUT: Duration = Duration::from_secs(5);

#[tokio::test]
async fn spawning_a_member_returns_before_the_round_settles() {
    let harness = MemberHarness::new();
    harness.seed().await;
    // 把终态等待挂住：这之后 `spawn` 还能返回，才说明它只是"受理"而不是"执行"。
    harness.runtime.hold_waits();

    let info = tokio::time::timeout(SPAWN_TIMEOUT, harness.spawn())
        .await
        .expect("the spawn call returns before the round settles")
        .expect("the round is accepted before it settles");

    assert_eq!(info.member_id, "member-id-explorer");
    assert_eq!(info.name, MEMBER);
    assert_eq!(info.member_agent_id.as_str(), MEMBER_SESSION);
    assert_eq!(info.color.as_deref(), Some(MEMBER_COLOR));
    assert_eq!(
        info.task_id, None,
        "task registration belongs to the task service"
    );
    assert_eq!(
        harness.rounds().await,
        1,
        "the round is registered before the caller returns"
    );
    assert_eq!(
        harness.manifest_member().await.status,
        MemberStatus::Running,
        "the archive is not settled while the round is in flight"
    );
    assert!(
        harness.leader_mailbox().await.is_empty(),
        "no report is written before the round settles"
    );

    // 建会话 → 绑身份 → 提交：三步都在调用方等待期间完成，参数是契约的一部分。
    let created = harness.session.created_sessions();
    assert_eq!(created.len(), 1);
    assert_eq!(
        created[0].session_id.as_ref().map(SessionId::as_str),
        Some(MEMBER_SESSION),
        "the member session id is the member agent id"
    );
    assert_eq!(
        created[0].parent_session_id.as_ref().map(SessionId::as_str),
        Some(LEADER_SESSION),
        "the member session is a child of the leader session"
    );
    assert_eq!(created[0].agent.as_deref(), Some("teammate"));
    assert_eq!(
        created[0].permission_mode,
        Some(PermissionMode::AcceptEdits),
        "the member permission mode name is mapped to the session contract"
    );

    // 提交给运行时的选项是冻结快照：改身份只能 dispose 后重建，这里把它钉在用例里。
    let requests = harness.runtime.requests();
    assert_eq!(requests.len(), 1);
    let options = &requests[0].agent_options;
    assert_eq!(options.agent_id.as_str(), MEMBER_SESSION);
    assert_eq!(
        options.parent_agent_id.as_ref().map(|id| id.as_str()),
        Some(LEADER_AGENT)
    );
    assert_eq!(options.agent_type, "teammate");
    assert_eq!(options.source, "team");
    assert_eq!(options.agent_name, MEMBER);
    assert_eq!(requests[0].steer, None);
    assert_eq!(requests[0].interactive, Some(false));
    assert_eq!(
        options.system_prompt,
        "You are a teammate in a multi-agent team. Work only on the task your leader gives you in this turn, then report back with a short summary.",
        "the system prompt is the fixed team prompt, not the task"
    );
    assert_eq!(requests[0].prompt.text, "explore the repository");
    assert_eq!(
        options.extras.get("codeagent.team.name"),
        Some(&serde_json::Value::String(TEAM.to_owned()))
    );
    assert_eq!(
        options.extras.get("codeagent.team.member"),
        Some(&serde_json::Value::String("member-id-explorer".to_owned())),
        "the `.member` extra carries the member id, matching the identity cross-check"
    );
    assert_eq!(
        options.extras.get("codeagent.team.color"),
        Some(&serde_json::Value::String(MEMBER_COLOR.to_owned()))
    );
    assert_eq!(
        options.extras.get("codeagent.team.role"),
        Some(&serde_json::Value::String("member".to_owned()))
    );
    assert_eq!(
        options.model.as_ref().map(|model| model.provider.as_str()),
        Some("main")
    );

    // 收尾：把挂住的等待放行，避免未结算的轮次留到下一个用例。
    harness.settle().await;
}

#[tokio::test]
async fn a_settled_round_turns_the_member_idle_and_writes_one_report() {
    let harness = MemberHarness::new();
    harness.seed().await;
    harness.runtime.hold_waits();
    harness.spawn().await.expect("the round is accepted");

    harness.settle().await;

    assert_eq!(
        harness.manifest_member().await.status,
        MemberStatus::Idle,
        "a settled round leaves the member idle"
    );
    let mailbox = harness.leader_mailbox().await;
    assert_eq!(
        mailbox.len(),
        1,
        "exactly one idle report per settled round"
    );
    let report = &mailbox[0];
    assert_eq!(report.sender, MEMBER);
    assert_eq!(report.recipient, "leader");
    assert!(
        report.body.is_none(),
        "protocol messages carry no plain body"
    );
    let Some(StructuredMessage::IdleReport {
        reason,
        completion,
        failure_reason,
        task_id,
        last_turn_summary,
    }) = report.structured.as_ref()
    else {
        panic!("the mailbox entry is an idle report: {report:?}");
    };
    assert_eq!(*reason, IdleReason::TurnFinished);
    assert_eq!(*completion, CompletionStatus::Completed);
    assert!(failure_reason.is_none());
    assert!(task_id.is_none(), "no task was registered for this member");
    assert_eq!(
        last_turn_summary.as_deref(),
        Some("done"),
        "the reply becomes the round summary"
    );
}

#[tokio::test]
async fn a_stopped_round_is_reported_as_stopped() {
    let harness = MemberHarness::new();
    harness.seed().await;
    harness.runtime.script_run_outcome(
        LoopOutcome::Stopped,
        Some("gave up"),
        Vec::new(),
        MemberHarness::default_usage(),
    );
    harness.runtime.hold_waits();
    harness.spawn().await.expect("the round is accepted");

    harness.settle().await;

    let mailbox = harness.leader_mailbox().await;
    assert_eq!(mailbox.len(), 1);
    let Some(StructuredMessage::IdleReport { completion, .. }) = mailbox[0].structured.as_ref()
    else {
        panic!("the mailbox entry is an idle report: {:?}", mailbox[0]);
    };
    assert_eq!(
        *completion,
        CompletionStatus::Stopped,
        "a round stopped before it finished must not be reported as completed"
    );
}

#[tokio::test]
async fn a_failed_round_reports_the_failure_and_still_frees_the_member() {
    let harness = MemberHarness::new();
    harness.seed().await;
    harness.runtime.script_run_outcome(
        LoopOutcome::Failed,
        None,
        Vec::new(),
        MemberHarness::default_usage(),
    );
    harness.runtime.hold_waits();
    harness.spawn().await.expect("the round is accepted");

    harness.settle().await;

    assert_eq!(
        harness.manifest_member().await.status,
        MemberStatus::Idle,
        "the roster has no failure state: a finished round leaves the member idle"
    );
    let mailbox = harness.leader_mailbox().await;
    assert_eq!(mailbox.len(), 1);
    let Some(StructuredMessage::IdleReport {
        completion,
        failure_reason,
        last_turn_summary,
        ..
    }) = mailbox[0].structured.as_ref()
    else {
        panic!("the mailbox entry is an idle report: {:?}", mailbox[0]);
    };
    assert_eq!(*completion, CompletionStatus::Failed);
    assert_eq!(failure_reason.as_deref(), Some("the round failed"));
    assert!(last_turn_summary.is_none());
}

#[tokio::test]
async fn an_idle_leader_is_woken_with_a_steering_run() {
    let harness = MemberHarness::new();
    harness.seed().await;
    harness.set_leader_options();
    harness.script_leader_status(VisibilityStatus::Idle);
    harness.runtime.hold_waits();
    harness.spawn().await.expect("the round is accepted");

    harness.settle().await;

    let leader = harness.leader_requests();
    assert_eq!(
        leader.len(),
        1,
        "an idle leader with unread mail is woken once"
    );
    let request = &leader[0];
    assert_eq!(request.session_id.as_str(), LEADER_SESSION);
    assert_eq!(
        request.steer,
        Some(true),
        "the wake-up is an explicit steering submission"
    );
    assert_eq!(
        request.interactive, None,
        "the wake-up must not change the leader's frozen interactive semantics"
    );
    assert_eq!(request.agent_options.agent_id.as_str(), LEADER_AGENT);
    assert!(
        request.prompt.text.contains(MEMBER),
        "the wake prompt names the member who reported: {}",
        request.prompt.text
    );
    assert!(
        request.prompt.text.contains("done"),
        "the wake prompt carries the summary"
    );
}

#[tokio::test]
async fn a_busy_leader_is_not_woken() {
    let harness = MemberHarness::new();
    harness.seed().await;
    harness.set_leader_options();
    harness.script_leader_status(VisibilityStatus::Busy);
    harness.runtime.hold_waits();
    harness.spawn().await.expect("the round is accepted");

    harness.settle().await;

    assert!(
        harness.leader_requests().is_empty(),
        "a busy leader already drained its mailbox this turn"
    );
    assert_eq!(
        harness.leader_mailbox().await.len(),
        1,
        "the report still waits in the mailbox"
    );
}

#[tokio::test]
async fn wake_leader_skips_an_empty_mailbox() {
    let harness = MemberHarness::new();
    harness.seed().await;
    harness.script_leader_status(VisibilityStatus::Idle);

    let woken = harness
        .layer()
        .wake_leader(TEAM, harness.leader_options(), "read your mailbox")
        .await
        .expect("the status check succeeds");

    assert!(!woken, "no unread mail means no wake-up");
    assert!(harness.leader_requests().is_empty());
}

#[tokio::test]
async fn a_team_without_a_leader_session_is_not_woken() {
    let harness = MemberHarness::new();
    harness.seed_without_leader_session().await;
    harness.set_leader_options();
    harness.script_leader_status(VisibilityStatus::Idle);
    harness.runtime.hold_waits();
    harness.spawn().await.expect("the round is accepted");

    harness.settle().await;

    assert_eq!(
        harness.leader_mailbox().await.len(),
        1,
        "the report is written even when the archive cannot name the leader session"
    );
    assert!(
        harness.leader_requests().is_empty(),
        "an archive without a leader session cannot be woken"
    );
}

#[tokio::test]
async fn draining_the_ledger_cancels_and_joins_every_round() {
    let harness = MemberHarness::new();
    harness.seed().await;
    harness.runtime.hold_waits();
    harness.spawn().await.expect("the round is accepted");
    assert_eq!(harness.rounds().await, 1);

    harness.layer().drain_rounds().await;

    assert_eq!(harness.rounds().await, 0, "the cancelled round is joined");
    assert!(
        harness.leader_mailbox().await.is_empty(),
        "a cancelled round writes no report"
    );
    assert_eq!(
        harness.manifest_member().await.status,
        MemberStatus::Running,
        "a cancelled round leaves the roster untouched: it never settled"
    );

    let error = harness
        .spawn()
        .await
        .expect_err("a drained ledger rejects new rounds");
    assert!(
        matches!(error, AgentCoordinationError::Internal { ref detail }
            if detail == "the member ledger is closed"),
        "the closed ledger reports a fixed sentence: {error:?}"
    );
    assert_eq!(
        harness.session.created_sessions().len(),
        1,
        "a rejected round creates no session"
    );
    assert_eq!(
        harness.runtime.requests().len(),
        1,
        "a rejected round submits no work"
    );

    // 幂等：第二次 drain 仍然成功。
    harness.layer().drain_rounds().await;

    // drain 只取消台账自持的轮次令牌，代次令牌不受影响：同一代里其他层的下一次操作不该被它
    // 顺带作废。
    assert!(
        !harness.signal().is_cancelled(),
        "draining the ledger must not cancel the generation signal"
    );
}

#[tokio::test]
async fn a_cancelled_generation_refuses_new_rounds() {
    let harness = MemberHarness::new();
    harness.seed().await;
    // 代次已经退出但台账还没 drain：新受理必须被拒绝，且不能留下会话或提交。
    harness.signal().cancel();

    let error = harness
        .spawn()
        .await
        .expect_err("a cancelled generation accepts no new rounds");

    assert!(
        matches!(error, AgentCoordinationError::Cancelled),
        "the refused round reports the cancellation, not an internal failure: {error:?}"
    );
    assert_eq!(harness.rounds().await, 0);
    assert!(
        harness.session.created_sessions().is_empty(),
        "no session is created for a round the generation will never settle"
    );
    assert!(harness.runtime.requests().is_empty());
}

#[tokio::test]
async fn settling_two_members_of_one_team_leaves_both_idle() {
    let harness = MemberHarness::new();
    harness.seed_two_members().await;
    harness.runtime.hold_waits();
    harness.spawn().await.expect("the first member is accepted");
    harness
        .spawn_member(harness.second_member())
        .await
        .expect("the second member is accepted");
    assert_eq!(harness.rounds_of(MEMBER).await, 1);
    assert_eq!(harness.rounds_of(SECOND_MEMBER).await, 1);

    // 一次放行两个等待：两轮同时进入结算，名册写入因此会撞上同一次 revision。
    harness.runtime.release_waits();
    harness.runtime.release_waits();
    harness.wait_rounds_of(MEMBER, 0).await;
    harness.wait_rounds_of(SECOND_MEMBER, 0).await;

    // 裁决 67 的核心断言：两次状态迁移都必须落盘，谁也吞不掉谁。
    assert_eq!(
        harness.manifest_member_named(MEMBER).await.status,
        MemberStatus::Idle
    );
    assert_eq!(
        harness.manifest_member_named(SECOND_MEMBER).await.status,
        MemberStatus::Idle
    );
    let mailbox = harness.leader_mailbox().await;
    assert_eq!(mailbox.len(), 2, "both settled rounds report");
    let mut senders: Vec<&str> = mailbox.iter().map(|entry| entry.sender.as_str()).collect();
    senders.sort_unstable();
    assert_eq!(senders, vec![MEMBER, SECOND_MEMBER]);
}

#[tokio::test]
async fn a_missing_leader_options_skips_the_wake() {
    let harness = MemberHarness::new();
    harness.seed().await;
    harness.script_leader_status(VisibilityStatus::Idle);
    harness.runtime.hold_waits();
    harness.spawn().await.expect("the round is accepted");

    // 协调器没有提供这个团队的 leader 选项：结算照常落盘，但唤醒降级为"不唤醒"。
    harness.settle().await;

    assert_eq!(
        harness.leader_mailbox().await.len(),
        1,
        "the report is written even when the leader cannot be woken"
    );
    assert!(
        harness.leader_requests().is_empty(),
        "without the frozen options the wake-up is skipped"
    );
}

#[tokio::test]
async fn leader_options_are_kept_per_team() {
    let harness = MemberHarness::new();
    harness.seed().await;
    harness.script_leader_status(VisibilityStatus::Idle);
    harness.set_leader_options_for(TEAM, "refactor");
    // 另一个团队的快照后写入：无键的槽位会被它覆盖，按团队索引则不会。
    harness.set_leader_options_for("another-team", "another-team");
    harness.runtime.hold_waits();
    harness.spawn().await.expect("the round is accepted");

    harness.settle().await;

    let leader = harness.leader_requests();
    assert_eq!(leader.len(), 1);
    assert_eq!(
        leader[0].agent_options.agent_name, "leader-refactor",
        "the wake-up uses the frozen options of its own team"
    );
}

#[tokio::test]
async fn a_queue_full_wake_up_degrades_to_no_wake() {
    let harness = MemberHarness::new();
    harness.seed().await;
    harness.script_leader_status(VisibilityStatus::Idle);
    // 邮箱里有一条汇报，状态也空闲：唤醒只剩"提交"这一步，让它撞上 QueueFull。
    harness.write_text_message(MEMBER, "note").await;
    harness.runtime.fail_run(AgentError::QueueFull);

    let woken = harness
        .layer()
        .wake_leader(TEAM, harness.leader_options(), "read your mailbox")
        .await
        .expect("a full queue degrades instead of failing");

    assert!(!woken, "a full input queue means no wake-up this turn");
}

#[tokio::test]
async fn another_wake_failure_propagates() {
    let harness = MemberHarness::new();
    harness.seed().await;
    harness.script_leader_status(VisibilityStatus::Idle);
    harness.write_text_message(MEMBER, "note").await;
    harness.runtime.fail_run(AgentError::InstanceFaulted);

    let error = harness
        .layer()
        .wake_leader(TEAM, harness.leader_options(), "read your mailbox")
        .await
        .expect_err("a real upstream failure is not a reason to skip the wake-up");

    assert!(
        matches!(error, AgentCoordinationError::Runtime { ref detail }
            if detail == "agent.runtime.instance_faulted"),
        "the stable upstream code is kept: {error:?}"
    );

    // leader 实例被宿主用别的选项装配时，冻结选项会撞 `AgentOptionsConflict`：这是一次装配口径
    // 不一致，不是本轮结算失败——按"本轮不唤醒"降级，汇报仍在邮箱里（设计 §14.1）。
    harness.runtime.fail_run(AgentError::AgentOptionsConflict);
    let woken = harness
        .layer()
        .wake_leader(TEAM, harness.leader_options(), "read your mailbox")
        .await
        .expect("an options mismatch degrades instead of failing the settle");
    assert!(!woken, "an assembly mismatch means no wake-up this turn");
}

#[tokio::test]
async fn a_protocol_message_does_not_wake_the_leader() {
    let harness = MemberHarness::new();
    harness.seed().await;
    harness.script_leader_status(VisibilityStatus::Idle);
    harness
        .write_protocol_message(
            MEMBER,
            StructuredMessage::CloseRequest {
                request_id: "request-1".to_owned(),
                expires_at: None,
            },
        )
        .await;

    let woken = harness
        .layer()
        .wake_leader(TEAM, harness.leader_options(), "read your mailbox")
        .await
        .expect("the status check succeeds");

    assert!(
        !woken,
        "protocol messages go to their own handlers, not to the wake-up path"
    );
    assert!(harness.leader_requests().is_empty());
}

#[tokio::test]
async fn a_plain_text_message_wakes_the_leader() {
    let harness = MemberHarness::new();
    harness.seed().await;
    harness.script_leader_status(VisibilityStatus::Idle);
    harness.write_text_message(MEMBER, "may I start?").await;

    let woken = harness
        .layer()
        .wake_leader(TEAM, harness.leader_options(), "read your mailbox")
        .await
        .expect("the status check succeeds");

    assert!(
        woken,
        "a plain report from a teammate wakes the idle leader"
    );
    assert_eq!(harness.leader_requests().len(), 1);
}

#[tokio::test]
async fn a_cancelled_generation_ends_the_round_without_settling_it() {
    let harness = MemberHarness::new();
    harness.seed().await;
    harness.runtime.hold_waits();
    harness.spawn().await.expect("the round is accepted");

    // 代次退出：装配先取消域内信号，随后才 drain。
    harness.signal().cancel();
    harness.wait_rounds(0).await;

    assert!(
        harness.leader_mailbox().await.is_empty(),
        "a round ended by the generation signal is not settled"
    );
    // 代次取消只结束轮次；关掉台账仍然只有 drain 一条路（此前的 spawn 已经被受理）。
    harness.layer().drain_rounds().await;
    let error = harness
        .spawn()
        .await
        .expect_err("a drained ledger rejects new rounds");
    assert!(
        matches!(error, AgentCoordinationError::Internal { .. }),
        "{error:?}"
    );
}

#[tokio::test]
async fn mark_idle_writes_the_report_for_a_finished_round() {
    // 结算路径的公开形态：不经过台账也能把一轮标记为空闲（协调器在恢复与关闭路径上会这样用）。
    let harness = MemberHarness::new();
    harness.seed().await;

    harness
        .layer()
        .mark_idle(TEAM, MEMBER, Some("all done"))
        .await
        .expect("a listed member can be settled");

    assert_eq!(harness.manifest_member().await.status, MemberStatus::Idle);
    let mailbox = harness.leader_mailbox().await;
    assert_eq!(mailbox.len(), 1);
    let Some(StructuredMessage::IdleReport {
        completion,
        last_turn_summary,
        ..
    }) = mailbox[0].structured.as_ref()
    else {
        panic!("the mailbox entry is an idle report: {:?}", mailbox[0]);
    };
    assert_eq!(*completion, CompletionStatus::Completed);
    assert_eq!(last_turn_summary.as_deref(), Some("all done"));
}

#[tokio::test]
async fn a_long_reply_is_reduced_to_the_summary_bound() {
    let harness = MemberHarness::new();
    harness.seed().await;
    let reply = "progress ".repeat(60);
    harness.runtime.script_completed(&reply);
    harness.runtime.hold_waits();
    harness.spawn().await.expect("the round is accepted");

    harness.settle().await;

    let mailbox = harness.leader_mailbox().await;
    let Some(StructuredMessage::IdleReport {
        last_turn_summary, ..
    }) = mailbox[0].structured.as_ref()
    else {
        panic!("the mailbox entry is an idle report: {:?}", mailbox[0]);
    };
    let summary = last_turn_summary
        .as_deref()
        .expect("the reply is summarised");
    assert!(
        summary.chars().count() <= WAKEUP_SUMMARY_MAX_CHARS,
        "the mailbox record and the wake prompt share one bound: {summary}"
    );
    assert!(
        summary.starts_with('…'),
        "a truncated summary keeps its tail, marked by the ellipsis: {summary}"
    );
}

#[tokio::test]
async fn a_blank_reply_has_no_summary() {
    let harness = MemberHarness::new();
    harness.seed().await;
    harness.runtime.script_completed("   ");
    harness.runtime.hold_waits();
    harness.spawn().await.expect("the round is accepted");

    harness.settle().await;

    let mailbox = harness.leader_mailbox().await;
    let Some(StructuredMessage::IdleReport {
        last_turn_summary, ..
    }) = mailbox[0].structured.as_ref()
    else {
        panic!("the mailbox entry is an idle report: {:?}", mailbox[0]);
    };
    assert!(
        last_turn_summary.is_none(),
        "a blank reply is not a summary"
    );
}

#[tokio::test]
async fn marking_an_unknown_member_reports_member_not_found() {
    let harness = MemberHarness::new();
    harness.seed().await;

    let error = harness
        .layer()
        .mark_status(TEAM, "ghost", MemberStatus::Idle)
        .await
        .expect_err("an unknown member cannot be marked");

    assert!(
        matches!(error, AgentCoordinationError::MemberNotFound { ref team_name, ref member_name }
            if team_name == TEAM && member_name == "ghost"),
        "{error:?}"
    );

    // 结算路径同样不隐式新增成员：没有成员行就没有可写的 idle 汇报。
    let error = harness
        .layer()
        .mark_idle(TEAM, "ghost", None)
        .await
        .expect_err("an unknown member cannot be settled");
    assert!(
        matches!(error, AgentCoordinationError::MemberNotFound { .. }),
        "{error:?}"
    );
    assert!(
        harness.leader_mailbox().await.is_empty(),
        "a rejected settlement writes no report"
    );
}

#[tokio::test]
async fn marking_a_member_updates_the_archive_revision() {
    let harness = MemberHarness::new();
    let seeded = harness.seed().await;
    assert_eq!(
        seeded.revision, 0,
        "the first write keeps the caller revision"
    );

    harness
        .layer()
        .mark_status(TEAM, MEMBER, MemberStatus::ShutdownRequested)
        .await
        .expect("a listed member can be marked");

    let stored = harness.archive_manifest().await;
    assert_eq!(stored.revision, 1, "the archive revision is bumped");
    assert_eq!(stored.members[0].status, MemberStatus::ShutdownRequested);
    assert!(
        stored.members[0].updated_at >= seeded.members[0].updated_at,
        "the member row records when it was last touched"
    );
}

#[tokio::test]
async fn spawning_on_an_existing_session_reports_the_mapped_error_without_a_round() {
    let harness = MemberHarness::new();
    harness.seed().await;
    harness.session.script_already_exists();

    let error = harness
        .spawn()
        .await
        .expect_err("an existing session id cannot be created twice");

    assert!(
        matches!(error, AgentCoordinationError::Runtime { ref detail }
            if detail == "the session already exists"),
        "the session error goes through the single translation point: {error:?}"
    );
    assert_eq!(
        harness.rounds().await,
        0,
        "a rejected spawn leaves no round"
    );
    assert!(
        harness.runtime.requests().is_empty(),
        "a rejected spawn submits no work"
    );
    assert!(harness.leader_mailbox().await.is_empty());
}

#[tokio::test]
async fn a_failed_submission_removes_the_membership_pointer() {
    let harness = MemberHarness::new();
    harness.seed().await;
    harness.runtime.fail_run(AgentError::InstanceFaulted);

    let error = harness
        .spawn()
        .await
        .expect_err("the runtime refuses the submission");

    assert!(
        matches!(error, AgentCoordinationError::Runtime { ref detail }
            if detail == "agent.runtime.instance_faulted"),
        "{error:?}"
    );
    // 会话已经建好但这一轮没跑起来：指针不能留着假装成员在册。
    let identity = harness
        .resolve_identity(&SessionId::from(MEMBER_SESSION))
        .await
        .expect("the pointer read succeeds");
    assert!(
        identity.is_none(),
        "a member that never started keeps no membership pointer"
    );
    assert_eq!(harness.rounds().await, 0);
}

#[tokio::test]
async fn a_pointer_failure_reports_the_metadata_error() {
    let harness = MemberHarness::new();
    harness.seed().await;
    // 会话元数据全部拒绝写入：`bind` 失败，失败路径上的 `unbind` 同样失败（只记 WARN）。
    harness.team_meta().script_not_active();

    let error = harness
        .spawn()
        .await
        .expect_err("a session that cannot take a pointer is not spawned");

    assert!(
        matches!(error, AgentCoordinationError::Meta { .. }),
        "the pointer failure is reported as a metadata failure: {error:?}"
    );
    assert!(
        harness.runtime.requests().is_empty(),
        "no work is submitted without a membership pointer"
    );
}
