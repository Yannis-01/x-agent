//! PR-9 协同消费方同槽验证（sdv_）：agent-coordination 的子代理三形态与团队
//! lifecycle 经 kernel 背书 facade（同一 AgentRuntimeService 槽）执行：受理回执、
//! wait_submission 终态、台账 submission 写回、status 忙闲、AgentOptions 身份复用
//! （extras 团队冻结键／interactive 继承／同会话异选项 AgentOptionsConflict）、
//! 后台台账与内核 run 关联。夹具：真实四端口装配＋脚本模型＋内存上游替身。
//!
//! 安全不变量：不双执行、取消收束、Unknown 不改 Cancelled、公开协议不变。

#[path = "support/kernel_coordination.rs"]
mod coord;

use std::sync::atomic::Ordering;
use std::time::Duration;

use agent_runtime_contracts::agent_kernel::RunState;
use agent_runtime_contracts::execution_and_scheduling::AbortDisposition;
use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, AgentKind, AgentOptions, LoopOutcome, ModelRef, Prompt, RunAgentRequest,
    RunDisposition, SubmissionId, SubmissionOutcome, VisibilityStatus,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeApi;
use agent_team_contracts::team::{CompletionStatus, IdleReason, MemberStatus, StructuredMessage};
use codeagent_plugin_agent_team::team::{Mailbox, NewMailboxEntry};
use codeagent_plugin_agent_team::team::{MemberLifecycle, SpawnMember};
use codeagent_plugin_subagent::subagent::SubagentResults;
use coord::kernel_assembly::{KernelAssembly, text_round, tool_round};
use coord::{
    CALLER_AGENT, CoordHarness, CoordTasks, MemoryArchive, MemoryMailbox, PARENT_SESSION, manifest,
    member, plan, script_model,
};
use core_contracts::{AgentId, SessionId};
use serde_json::Value;
use subagent_contracts::subagent::{DispatchResult, SubagentForm, SubagentStatus};

/// 团队冻结系统提示（与 lifecycle::TEAM_SYSTEM_PROMPT 逐字一致）。
const TEAM_SYSTEM_PROMPT: &str = "You are a teammate in a multi-agent team. Work only on the task your leader gives you in this turn, then report back with a short summary.";

/// 有界轮询：条件成立即返回，超时 panic（测试护栏）。
async fn wait_until(mut condition: impl FnMut() -> bool, what: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while !condition() {
        assert!(tokio::time::Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// 子代理选项：与 run_options::agent_options(plan) 逐字段同形（sync 形态）。
fn subagent_options(agent_id: &str) -> AgentOptions {
    AgentOptions {
        agent_id: agent_id.into(),
        parent_agent_id: Some(CALLER_AGENT.into()),
        agent_name: "reviewer".to_owned(),
        agent_type: "reviewer".to_owned(),
        agent_kind: Some(AgentKind::Sync),
        system_prompt: "You are a reviewer.".to_owned(),
        extras: Default::default(),
        presenter: agent_runtime_contracts::execution_and_scheduling::AgentPresenter {
            model: Some(script_model()),
            ..Default::default()
        },
        source: "subagent".to_owned(),
    }
}

/// 成员选项：与 lifecycle::member_options 逐字段同形（四键冻结 extras）。
fn member_options(
    agent_id: &str,
    name: &str,
    member_id: &str,
    color: Option<&str>,
) -> AgentOptions {
    AgentOptions {
        agent_id: agent_id.into(),
        parent_agent_id: Some("leader-agent".into()),
        agent_name: name.to_owned(),
        agent_type: "teammate".to_owned(),
        agent_kind: None,
        system_prompt: TEAM_SYSTEM_PROMPT.to_owned(),
        extras: [
            (
                "codeagent.team.name".to_owned(),
                Value::String("alpha".to_owned()),
            ),
            (
                "codeagent.team.member".to_owned(),
                Value::String(member_id.to_owned()),
            ),
            (
                "codeagent.team.color".to_owned(),
                match color {
                    Some(color) => Value::String(color.to_owned()),
                    None => Value::Null,
                },
            ),
            (
                "codeagent.team.role".to_owned(),
                Value::String("member".to_owned()),
            ),
        ]
        .into_iter()
        .collect(),
        presenter: agent_runtime_contracts::execution_and_scheduling::AgentPresenter {
            model: Some(script_model()),
            ..Default::default()
        },
        source: "team".to_owned(),
    }
}

fn request(session: &str, text: &str, options: AgentOptions) -> RunAgentRequest {
    RunAgentRequest::new(SessionId::from(session), Prompt::text(text), options)
}

fn started_run(
    receipt: &agent_runtime_contracts::execution_and_scheduling::RunAgentReceipt,
) -> String {
    let RunDisposition::Started { run_id } = &receipt.disposition else {
        panic!(
            "expected Started disposition, got {:?}",
            receipt.disposition
        );
    };
    run_id.as_str().to_owned()
}

/// 同步子代理经 facade：建子会话 → run_agent 受理 → wait_submission 终态 →
/// 台账 submission 写回；内核只执行一次，status 忙闲随终态收束。
#[tokio::test]
async fn sdv_sync_subagent_via_facade_receipt_wait_and_ledger() {
    let assembly = KernelAssembly::text_only(vec![text_round("echo: sync work")]).await;
    let harness = CoordHarness::new(&assembly, true, CoordTasks::disabled());
    let result = harness
        .dispatch(plan("child-sync", SubagentForm::Sync, "review this"))
        .await
        .expect("sync execution");
    let DispatchResult::Sync(sync) = result else {
        panic!("expected sync result");
    };
    assert_eq!(sync.content.as_deref(), Some("echo: sync work"));
    assert_eq!(sync.actual_form, SubagentForm::Sync);
    assert_eq!(sync.agent_id, AgentId::from("child-sync"));

    // 子会话：session_id = agent_id，父会话 = 调用方会话。
    let created = harness.session.created_sessions();
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].session_id, Some(SessionId::from("child-sync")));
    assert_eq!(
        created[0].parent_session_id,
        Some(SessionId::from(PARENT_SESSION))
    );

    // 台账 submission 写回：记录里的提交标识就是 facade 受理回执的标识。
    let record = harness
        .results
        .record(
            &SessionId::from(PARENT_SESSION),
            &AgentId::from("child-sync"),
        )
        .await
        .expect("dispatch record");
    let submission = record.submission_id.clone().expect("submission recorded");
    assert!(
        submission.contains("-s1"),
        "first submission of the instance: {submission}"
    );
    assert_eq!(record.status, SubagentStatus::Completed); // 协调器成功路径写终态

    // 经 facade 重 wait：同一终态报告（幂等），run 与身份登记簿一致。
    let session = SessionId::from("child-sync");
    let report = harness
        .facade
        .wait_submission(&session, &SubmissionId::from(submission.clone()))
        .await
        .expect("wait via facade");
    let SubmissionOutcome::Executed(run) = &report.outcome else {
        panic!("expected Executed, got {:?}", report.outcome);
    };
    assert_eq!(run.outcome, LoopOutcome::Completed);
    assert_eq!(run.reply.as_deref(), Some("echo: sync work"));
    let (_, current) = harness
        .facade
        .identity()
        .current(&session)
        .expect("identity")
        .expect("registered");
    assert_eq!(
        report.run_id.as_ref().map(|id| id.as_str().to_owned()),
        Some(current.as_str().to_owned())
    );

    // status 忙闲：终态后空闲；内核只发送一次。
    let snapshot = harness.facade.status(&session).expect("status");
    assert_eq!(snapshot.agent_state.status, VisibilityStatus::Idle);
    assert!(snapshot.interactive);
    assert_eq!(assembly.sends.load(Ordering::SeqCst), 1);
    harness.drain_background().await;
    assembly.retire().await;
}

/// 子代理实例的 AgentOptions 复用：同身份后续提交受理（运行期旋钮可刷新、
/// 未声明沿用），身份字段改写一律 AgentOptionsConflict 且不进入内核。
#[tokio::test]
async fn sdv_subagent_options_identity_conflict_and_knob_refresh_via_facade() {
    let assembly = KernelAssembly::text_only(vec![
        text_round("first"),
        text_round("knob refresh"),
        text_round("undeclared keeps"),
    ])
    .await;
    let harness = CoordHarness::new(&assembly, true, CoordTasks::disabled());
    harness
        .dispatch(plan("child-opts", SubagentForm::Sync, "first task"))
        .await
        .expect("sync execution");
    let session = SessionId::from("child-opts");
    let instance = harness
        .facade
        .status(&session)
        .expect("status")
        .identity
        .agent_instance_id;
    let sends_before = assembly.sends.load(Ordering::SeqCst);

    // 身份字段改写：名字、形态、父代理、来源 —— 全部冲突，不双执行。
    for mutate in [
        |options: &mut AgentOptions| options.agent_name = "other-name".to_owned(),
        |options: &mut AgentOptions| options.agent_kind = Some(AgentKind::Background),
        |options: &mut AgentOptions| options.parent_agent_id = Some("other-parent".into()),
        |options: &mut AgentOptions| options.source = "other-source".to_owned(),
    ] {
        let mut options = subagent_options("child-opts");
        mutate(&mut options);
        let error = harness
            .facade
            .run_agent(request("child-opts", "conflicting input", options))
            .await
            .expect_err("identity change must conflict");
        assert_eq!(error, AgentError::AgentOptionsConflict);
    }
    assert_eq!(
        assembly.sends.load(Ordering::SeqCst),
        sends_before,
        "conflicts never enter the kernel"
    );

    // 运行期旋钮刷新：model 非空即覆盖（推理强度旋钮，路由保持脚本固定值），
    // 受理为新提交（同一实例）。
    let mut refreshed = subagent_options("child-opts");
    refreshed.presenter.model = Some(ModelRef {
        reasoning_effort: Some("high".to_owned()),
        ..script_model()
    });
    let receipt = harness
        .facade
        .run_agent(request("child-opts", "knob refresh", refreshed))
        .await
        .expect("knob refresh accepted");
    assert_eq!(receipt.instance_id, instance, "same instance generation");
    assert!(receipt.submission_id.as_str().contains("-s2"));
    let report = harness
        .facade
        .wait_submission(&session, &receipt.submission_id)
        .await
        .expect("wait");
    assert!(matches!(report.outcome, SubmissionOutcome::Executed(_)));

    // 未声明沿用：model None 不抹掉实例当前模型（运行期旋钮）；身份字段仍须逐字段一致。
    let mut undeclared = subagent_options("child-opts");
    undeclared.presenter.model = None;
    let receipt = harness
        .facade
        .run_agent(request("child-opts", "undeclared keeps", undeclared))
        .await
        .expect("undeclared fields keep current values");
    assert_eq!(receipt.instance_id, instance);
    harness
        .facade
        .wait_submission(&session, &receipt.submission_id)
        .await
        .expect("wait");
    // 沿用后的身份仍然守护：source 仍是 subagent，改写即冲突。
    let mut changed = subagent_options("child-opts");
    changed.source = "team".to_owned();
    assert_eq!(
        harness
            .facade
            .run_agent(request("child-opts", "still guarded", changed))
            .await
            .expect_err("retained identity is still guarded"),
        AgentError::AgentOptionsConflict
    );
    assert_eq!(assembly.sends.load(Ordering::SeqCst), 3);
    harness.drain_background().await;
    assembly.retire().await;
}

/// 团队成员经 facade：四键冻结 extras 逐字段传递；同成员后续轮次同选项受理，
/// 改 extras（含缺键）/名字/来源一律 AgentOptionsConflict；model 旋钮可刷新。
#[tokio::test]
async fn sdv_team_member_extras_frozen_keys_via_facade() {
    let assembly = KernelAssembly::text_only(vec![
        text_round("echo: member round"),
        text_round("echo: second round"),
        text_round("echo: model refresh"),
    ])
    .await;
    let harness = CoordHarness::new(&assembly, true, CoordTasks::available(harness_root()));
    let archive = MemoryArchive::new();
    let mailbox = MemoryMailbox::new();
    // 协调器先把成员行写进档案（状态 Running），再派生本轮。
    let mut row = member("m-1", "alice", "member-alice", Some("#ef4444"));
    row.status = MemberStatus::Running;
    archive.insert(manifest("alpha", "leader-session", vec![row.clone()]));
    let (lifecycle, _ledger, identity) = harness.team(archive.clone(), mailbox.clone());
    let info = lifecycle
        .spawn(SpawnMember {
            team_name: "alpha".to_owned(),
            member: row,
            task_prompt: "do the work".to_owned(),
            caller_session: SessionId::from("leader-session"),
            caller_agent: AgentId::from("leader-agent"),
        })
        .await
        .expect("spawn member");
    assert!(info.task_id.is_some());
    // 归属指针已绑定（先档案后指针）。
    let pointer = identity
        .pointer(&SessionId::from("member-alice"))
        .expect("pointer bound");
    assert_eq!(pointer.member_id, "m-1");
    // 等本轮结算（名册置 idle）。
    wait_until(
        || {
            archive
                .get("alpha")
                .and_then(|m| m.members.first().map(|member| member.status))
                == Some(MemberStatus::Idle)
        },
        "member round did not settle",
    )
    .await;

    let session = SessionId::from("member-alice");
    let instance = harness
        .facade
        .status(&session)
        .expect("status")
        .identity
        .agent_instance_id;
    let sends_before = assembly.sends.load(Ordering::SeqCst);

    // 同选项后续轮次：受理为新提交，同一实例。
    let receipt = harness
        .facade
        .run_agent(request(
            "member-alice",
            "second round",
            member_options("member-alice", "alice", "m-1", Some("#ef4444")),
        ))
        .await
        .expect("identical frozen options accepted");
    assert_eq!(receipt.instance_id, instance);
    assert!(receipt.submission_id.as_str().contains("-s2"));
    harness
        .facade
        .wait_submission(&session, &receipt.submission_id)
        .await
        .expect("wait");

    // extras 冻结键守护：改色、缺色键、改成员标识、改名、改来源都冲突。
    let mut changed_color = member_options("member-alice", "alice", "m-1", Some("#ef4444"));
    changed_color.extras.insert(
        "codeagent.team.color".to_owned(),
        Value::String("#000000".to_owned()),
    );
    let mut missing_color = member_options("member-alice", "alice", "m-1", Some("#ef4444"));
    missing_color.extras.remove("codeagent.team.color");
    let mut changed_member = member_options("member-alice", "alice", "m-1", Some("#ef4444"));
    changed_member.extras.insert(
        "codeagent.team.member".to_owned(),
        Value::String("m-2".to_owned()),
    );
    let mut changed_name = member_options("member-alice", "alice", "m-1", Some("#ef4444"));
    changed_name.agent_name = "alice-renamed".to_owned();
    let mut changed_source = member_options("member-alice", "alice", "m-1", Some("#ef4444"));
    changed_source.source = "subagent".to_owned();
    for options in [
        changed_color,
        missing_color,
        changed_member,
        changed_name,
        changed_source,
    ] {
        assert_eq!(
            harness
                .facade
                .run_agent(request("member-alice", "identity change", options))
                .await
                .expect_err("frozen identity must conflict"),
            AgentError::AgentOptionsConflict
        );
    }
    assert_eq!(
        assembly.sends.load(Ordering::SeqCst),
        sends_before + 1,
        "conflicts never enter the kernel"
    );

    // model 是运行期旋钮：刷新受理（第三轮；推理强度旋钮，路由保持脚本固定值）。
    let mut refreshed = member_options("member-alice", "alice", "m-1", Some("#ef4444"));
    refreshed.presenter.model = Some(ModelRef {
        reasoning_effort: Some("high".to_owned()),
        ..script_model()
    });
    let receipt = harness
        .facade
        .run_agent(request("member-alice", "model refresh", refreshed))
        .await
        .expect("model knob refresh accepted");
    assert_eq!(receipt.instance_id, instance);
    harness
        .facade
        .wait_submission(&session, &receipt.submission_id)
        .await
        .expect("wait");
    assert_eq!(assembly.sends.load(Ordering::SeqCst), 3);
    lifecycle.drain_rounds().await;
    harness.drain_background().await;
    assembly.retire().await;
}

/// 实例代次口径：同一实例的多次提交共享 instance_id（提交序号递增）；
/// 同一逻辑输入幂等重放不双执行；dispose 后重建才获得新代次。
#[tokio::test]
async fn sdv_facade_instance_generation_and_idempotent_replay() {
    let assembly = KernelAssembly::text_only(vec![
        text_round("first"),
        text_round("second"),
        text_round("third"),
    ])
    .await;
    let harness = CoordHarness::new(&assembly, true, CoordTasks::disabled());
    let options = || {
        let mut options = AgentOptions::new("session-gen".into(), "assistant");
        options.presenter.model = Some(script_model());
        options
    };
    let first = harness
        .facade
        .run_agent(request("session-gen", "hello", options()))
        .await
        .expect("first");
    assert!(first.instance_id.as_str().contains("-i1"));
    let replay = harness
        .facade
        .run_agent(request("session-gen", "hello", options()))
        .await
        .expect("replay");
    assert_eq!(replay, first, "same logical input replays the receipt");
    let session = SessionId::from("session-gen");
    harness
        .facade
        .wait_submission(&session, &first.submission_id)
        .await
        .expect("wait first");
    assert_eq!(
        assembly.sends.load(Ordering::SeqCst),
        1,
        "replay never double-executes"
    );

    let second = harness
        .facade
        .run_agent(request("session-gen", "second input", options()))
        .await
        .expect("second");
    assert_eq!(
        second.instance_id, first.instance_id,
        "same instance across submissions"
    );
    assert!(second.submission_id.as_str().contains("-s2"));
    assert_ne!(started_run(&second), started_run(&first));
    harness
        .facade
        .wait_submission(&session, &second.submission_id)
        .await
        .expect("wait second");

    harness.facade.dispose(&session).await.expect("dispose");
    let third = harness
        .facade
        .run_agent(request("session-gen", "third input", options()))
        .await
        .expect("third");
    assert!(
        third.instance_id.as_str().contains("-i2"),
        "new generation after dispose"
    );
    assert!(third.submission_id.as_str().contains("-s1"));
    harness
        .facade
        .wait_submission(&session, &third.submission_id)
        .await
        .expect("wait third");
    assert_eq!(assembly.sends.load(Ordering::SeqCst), 3);
    harness.drain_background().await;
    assembly.retire().await;
}

/// 后台子代理经 facade：受理即返回（不等待），任务登记归属父会话，submission
/// 写回台账；后台监控台账经 facade wait_submission 等内核终态并结算任务与记录。
#[tokio::test]
async fn sdv_background_subagent_via_facade_task_settlement() {
    let assembly = KernelAssembly::text_only(vec![text_round("echo: bg work")]).await;
    let harness = CoordHarness::new(&assembly, true, CoordTasks::available(harness_root()));
    let result = harness
        .dispatch(plan(
            "child-bg",
            SubagentForm::Background,
            "background task",
        ))
        .await
        .expect("background execution");
    let DispatchResult::Background(background) = result else {
        panic!("expected background result");
    };
    assert_eq!(background.agent_id, AgentId::from("child-bg"));
    assert_eq!(
        background.result_owner,
        subagent_contracts::subagent::ResultOwner::Parent
    );

    // 任务登记：归属父会话（owner/root/parent），计入子代理。
    let registrations = harness.tasks.registrations();
    assert_eq!(registrations.len(), 1);
    assert_eq!(
        registrations[0].owner_session_id,
        SessionId::from(PARENT_SESSION)
    );
    assert_eq!(
        registrations[0].root_session_id,
        SessionId::from(PARENT_SESSION)
    );
    assert_eq!(
        registrations[0].parent_session_id,
        Some(SessionId::from(PARENT_SESSION))
    );
    assert!(registrations[0].counts_as_subagent);

    // 受理后立刻写回 submission 与任务编号；记录进入 Running。
    let record = harness
        .results
        .record(&SessionId::from(PARENT_SESSION), &AgentId::from("child-bg"))
        .await
        .expect("record");
    let submission = record.submission_id.clone().expect("submission recorded");
    assert_eq!(record.task_id, background.task_id);
    assert_eq!(record.status, SubagentStatus::Running);

    // 后台监控台账经 facade 等内核终态：任务与记录都按报告结算。
    wait_until(
        || !harness.tasks.finishes().is_empty(),
        "background task did not settle",
    )
    .await;
    let finishes = harness.tasks.finishes();
    assert_eq!(
        finishes[0].0,
        background
            .task_id
            .clone()
            .expect("a background result carries the registered task id")
    );
    assert_eq!(
        finishes[0].1.status,
        subagent_contracts::ports::TaskTerminalStatus::Completed
    );
    assert_eq!(finishes[0].1.summary.as_deref(), Some("echo: bg work"));
    let record = harness
        .results
        .record(&SessionId::from(PARENT_SESSION), &AgentId::from("child-bg"))
        .await
        .expect("record after settle");
    assert_eq!(record.status, SubagentStatus::Completed);

    // 台账里的提交标识与内核 run 关联：经 facade 重 wait 得到同一终态。
    let session = SessionId::from("child-bg");
    let report = harness
        .facade
        .wait_submission(&session, &SubmissionId::from(submission))
        .await
        .expect("wait via facade");
    let SubmissionOutcome::Executed(run) = &report.outcome else {
        panic!("expected Executed");
    };
    assert_eq!(run.outcome, LoopOutcome::Completed);
    let (_, current) = harness
        .facade
        .identity()
        .current(&session)
        .expect("identity")
        .expect("registered");
    assert_eq!(
        report.run_id.as_ref().map(|id| id.as_str().to_owned()),
        Some(current.as_str().to_owned())
    );
    assert_eq!(assembly.sends.load(Ordering::SeqCst), 1);
    harness.drain_background().await;
    assembly.retire().await;
}

/// 继承型 fork 经 facade：父会话身份先登记，分叉后子会话身份＝子会话标识、
/// 父代理＝调用方；父链接改写被 admission 拒绝；任务经内核终态结算。
#[tokio::test]
async fn sdv_inherit_fork_via_facade_parent_identity_and_settlement() {
    let assembly = KernelAssembly::text_only(vec![
        text_round("parent work"),
        text_round("echo: forked work"),
        text_round("identity verified"),
    ])
    .await;
    let harness = CoordHarness::new(&assembly, true, CoordTasks::available(harness_root()));
    // 父会话先在 facade 登记（继承判定读它的交互式快照）。
    let mut parent_options = AgentOptions::new(PARENT_SESSION.into(), "assistant");
    parent_options.presenter.model = Some(script_model());
    let parent_receipt = harness
        .facade
        .run_agent(request(PARENT_SESSION, "parent work", parent_options))
        .await
        .expect("parent run");
    harness
        .facade
        .wait_submission(
            &SessionId::from(PARENT_SESSION),
            &parent_receipt.submission_id,
        )
        .await
        .expect("parent wait");

    let result = harness
        .dispatch(plan(
            "planned-child",
            SubagentForm::InheritFork,
            "forked task",
        ))
        .await
        .expect("inherit fork");
    let DispatchResult::Inherited(inherited) = result else {
        panic!("expected inherited result");
    };
    assert_eq!(inherited.agent_id, AgentId::from("forked-child"));
    // 分叉源是父会话，父链接与请求一致。
    let forks = harness.session.fork_calls();
    assert_eq!(forks.len(), 1);
    assert_eq!(forks[0].0, SessionId::from(PARENT_SESSION));
    assert_eq!(
        forks[0].1.mode,
        context_management_contracts::session::ForkMode::Clone
    );

    // 记录迁到子会话标识；submission 写回；任务结算。
    let record = harness
        .results
        .record(
            &SessionId::from(PARENT_SESSION),
            &AgentId::from("forked-child"),
        )
        .await
        .expect("rekeyed record");
    let submission = record.submission_id.clone().expect("submission recorded");
    assert_eq!(record.task_id, inherited.task_id);
    wait_until(
        || !harness.tasks.finishes().is_empty(),
        "forked task did not settle",
    )
    .await;
    assert_eq!(
        harness.tasks.finishes()[0].1.status,
        subagent_contracts::ports::TaskTerminalStatus::Completed
    );

    // 子代理继承的父身份经 facade 守护：改父代理即冲突。
    let child_session = SessionId::from("forked-child");
    let mut options = subagent_options("forked-child");
    options.agent_kind = Some(AgentKind::InheritFork);
    let mut orphan = options.clone();
    orphan.parent_agent_id = Some("other-parent".into());
    assert_eq!(
        harness
            .facade
            .run_agent(request("forked-child", "orphan attempt", orphan))
            .await
            .expect_err("parent identity must be stable"),
        AgentError::AgentOptionsConflict
    );
    // 同身份新输入受理（第三轮）。
    let receipt = harness
        .facade
        .run_agent(request("forked-child", "continue work", options))
        .await
        .expect("same identity accepted");
    harness
        .facade
        .wait_submission(&child_session, &receipt.submission_id)
        .await
        .expect("wait");
    // 台账提交标识对应内核真实终态。
    let report = harness
        .facade
        .wait_submission(&child_session, &SubmissionId::from(submission))
        .await
        .expect("wait recorded submission");
    assert!(matches!(report.outcome, SubmissionOutcome::Executed(_)));
    assert_eq!(assembly.sends.load(Ordering::SeqCst), 3);
    harness.drain_background().await;
    assembly.retire().await;
}

/// 静默继承型经 facade：不登记任务、只留内存记录；监控经 facade 等终态写回记录。
#[tokio::test]
async fn sdv_silent_fork_via_facade_no_task_and_record_settlement() {
    let assembly = KernelAssembly::text_only(vec![
        text_round("parent work"),
        text_round("echo: silent work"),
    ])
    .await;
    let harness = CoordHarness::new(&assembly, true, CoordTasks::disabled());
    let mut parent_options = AgentOptions::new(PARENT_SESSION.into(), "assistant");
    parent_options.presenter.model = Some(script_model());
    let parent_receipt = harness
        .facade
        .run_agent(request(PARENT_SESSION, "parent work", parent_options))
        .await
        .expect("parent run");
    harness
        .facade
        .wait_submission(
            &SessionId::from(PARENT_SESSION),
            &parent_receipt.submission_id,
        )
        .await
        .expect("parent wait");

    let mut requested = plan("planned-silent", SubagentForm::InheritFork, "silent task");
    requested.input.silent = Some(true);
    let result = harness.dispatch(requested).await.expect("silent fork");
    // 静默不是独立结果形态：继承型仍是 `Inherited`，只是没有任务编号。
    let DispatchResult::Inherited(inherited) = result else {
        panic!("a silent fork is still an inherited fork");
    };
    assert_eq!(inherited.agent_id, AgentId::from("forked-child"));
    assert!(
        inherited.task_id.is_none(),
        "a silent fork has no registered task id"
    );
    assert!(
        harness.tasks.registrations().is_empty(),
        "silent fork registers no task"
    );
    let record = harness
        .results
        .record(
            &SessionId::from(PARENT_SESSION),
            &AgentId::from("forked-child"),
        )
        .await
        .expect("silent record");
    assert!(record.submission_id.is_some());
    assert!(record.task_id.is_none());
    // 无任务监视经 facade 等终态：内存记录收场为 Completed。
    let results = std::sync::Arc::clone(&harness.results) as std::sync::Arc<dyn SubagentResults>;
    wait_until(
        || {
            let results = std::sync::Arc::clone(&results);
            futures_util::future::FutureExt::now_or_never(async move {
                results
                    .get_result(
                        &SessionId::from(PARENT_SESSION),
                        &AgentId::from("forked-child"),
                    )
                    .await
            })
            .is_some_and(|result| result.is_ok_and(|view| view.status == SubagentStatus::Completed))
        },
        "silent fork record did not settle",
    )
    .await;
    assert_eq!(assembly.sends.load(Ordering::SeqCst), 2);
    harness.drain_background().await;
    assembly.retire().await;
}

/// 团队 lifecycle 经 facade：建成员会话→绑指针→run_agent 受理→任务登记→台账；
/// 内核终态后名册置 idle、恰好一条 idle 汇报、任务按报告结算。
#[tokio::test]
async fn sdv_team_lifecycle_spawn_settle_roster_mailbox_task() {
    let assembly = KernelAssembly::text_only(vec![text_round("echo: member work")]).await;
    let harness = CoordHarness::new(&assembly, true, CoordTasks::available(harness_root()));
    let archive = MemoryArchive::new();
    let mailbox = MemoryMailbox::new();
    let mut row = member("m-1", "alice", "member-alice", Some("#ef4444"));
    row.status = MemberStatus::Running;
    archive.insert(manifest("alpha", "leader-session", vec![row.clone()]));
    let (lifecycle, ledger, identity) = harness.team(archive.clone(), mailbox.clone());
    let info = lifecycle
        .spawn(SpawnMember {
            team_name: "alpha".to_owned(),
            member: row,
            task_prompt: "member task".to_owned(),
            caller_session: SessionId::from("leader-session"),
            caller_agent: AgentId::from("leader-agent"),
        })
        .await
        .expect("spawn");
    assert_eq!(info.member_agent_id, AgentId::from("member-alice"));
    let task_id = info.task_id.clone().expect("task registered");

    // 成员会话：session_id = 成员代理标识，父会话 = leader，agent = teammate。
    let created = harness.session.created_sessions();
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].session_id, Some(SessionId::from("member-alice")));
    assert_eq!(
        created[0].parent_session_id,
        Some(SessionId::from("leader-session"))
    );
    assert_eq!(created[0].agent.as_deref(), Some("teammate"));
    assert!(identity.pointer(&SessionId::from("member-alice")).is_some());
    // 任务归属 leader 会话，不计入子代理并发。
    let registrations = harness.tasks.registrations();
    assert_eq!(registrations.len(), 1);
    assert_eq!(
        registrations[0].owner_session_id,
        SessionId::from("leader-session")
    );
    assert!(!registrations[0].counts_as_subagent);
    assert_eq!(registrations[0].description, "alice round");

    // 内核终态 → 结算：名册 idle、一条 idle 汇报、任务 Completed、轮次归零。
    wait_until(
        || {
            archive
                .get("alpha")
                .and_then(|m| m.members.first().map(|member| member.status))
                == Some(MemberStatus::Idle)
        },
        "member round did not settle",
    )
    .await;
    let entries = mailbox.entries();
    assert_eq!(
        entries.len(),
        1,
        "exactly one idle report on the success path"
    );
    let Some(StructuredMessage::IdleReport {
        completion,
        task_id: report_task,
        last_turn_summary,
        ..
    }) = &entries[0].structured
    else {
        panic!("expected idle report, got {:?}", entries[0].structured);
    };
    assert_eq!(*completion, CompletionStatus::Completed);
    assert_eq!(*report_task, Some(task_id.clone()));
    assert_eq!(last_turn_summary.as_deref(), Some("echo: member work"));
    let finishes = harness.tasks.finishes();
    assert_eq!(finishes.len(), 1);
    assert_eq!(finishes[0].0, task_id);
    assert_eq!(
        finishes[0].1.status,
        subagent_contracts::ports::TaskTerminalStatus::Completed
    );
    assert!(finishes[0].1.usage.is_some());
    assert_eq!(lifecycle.running_rounds("alpha", "alice").await, 0);
    assert_eq!(
        ledger
            .lock()
            .expect("ledger lock")
            .running_rounds("alpha", "alice"),
        0
    );
    // facade 侧：成员实例空闲，内核只执行一次。
    let snapshot = harness
        .facade
        .status(&SessionId::from("member-alice"))
        .expect("status");
    assert_eq!(snapshot.agent_state.status, VisibilityStatus::Idle);
    assert_eq!(assembly.sends.load(Ordering::SeqCst), 1);
    lifecycle.drain_rounds().await;
    harness.drain_background().await;
    assembly.retire().await;
}

/// 非交互进程（headless）：facade 快照如实投影 interactive=false，继承型 fork
/// 在分叉之前被拒绝（与 v2 同口径），不留孤儿分叉。
#[tokio::test]
async fn sdv_non_interactive_facade_refuses_inherit_fork_before_forking() {
    let assembly = KernelAssembly::text_only(vec![text_round("parent work")]).await;
    let harness = CoordHarness::new(&assembly, false, CoordTasks::available(harness_root()));
    let mut parent_options = AgentOptions::new(PARENT_SESSION.into(), "assistant");
    parent_options.presenter.model = Some(script_model());
    let receipt = harness
        .facade
        .run_agent(request(PARENT_SESSION, "parent work", parent_options))
        .await
        .expect("parent run");
    harness
        .facade
        .wait_submission(&SessionId::from(PARENT_SESSION), &receipt.submission_id)
        .await
        .expect("parent wait");
    let snapshot = harness
        .facade
        .status(&SessionId::from(PARENT_SESSION))
        .expect("status");
    assert!(
        !snapshot.interactive,
        "headless launch projects non-interactive"
    );
    assert!(
        harness
            .facade
            .list()
            .expect("list")
            .iter()
            .all(|s| !s.interactive)
    );

    let error = harness
        .dispatch(plan(
            "planned-child",
            SubagentForm::InheritFork,
            "forked task",
        ))
        .await
        .expect_err("non-interactive parent cannot inherit");
    assert_eq!(error.code(), "inherit_fork_not_interactive");
    assert!(
        harness.session.fork_calls().is_empty(),
        "refusal happens before forking"
    );
    assert_eq!(assembly.sends.load(Ordering::SeqCst), 1);
    harness.drain_background().await;
    assembly.retire().await;
}

/// 交互式进程：全部实例（父会话与子代理）共享同一 interactive=true 快照。
#[tokio::test]
async fn sdv_interactive_facade_snapshot_shared_by_every_instance() {
    let assembly =
        KernelAssembly::text_only(vec![text_round("parent work"), text_round("child work")]).await;
    let harness = CoordHarness::new(&assembly, true, CoordTasks::disabled());
    let mut parent_options = AgentOptions::new(PARENT_SESSION.into(), "assistant");
    parent_options.presenter.model = Some(script_model());
    let receipt = harness
        .facade
        .run_agent(request(PARENT_SESSION, "parent work", parent_options))
        .await
        .expect("parent run");
    harness
        .facade
        .wait_submission(&SessionId::from(PARENT_SESSION), &receipt.submission_id)
        .await
        .expect("parent wait");
    harness
        .dispatch(plan("child-interactive", SubagentForm::Sync, "child task"))
        .await
        .expect("sync child");
    let snapshots = harness.facade.list().expect("list");
    assert_eq!(snapshots.len(), 2);
    assert!(
        snapshots.iter().all(|s| s.interactive),
        "interactive is a process-level fact"
    );
    harness.drain_background().await;
    assembly.retire().await;
}

/// leader 唤醒经 facade：冻结 leader 选项与宿主首轮装配按合并规则对齐后受理；
/// 后续唤醒同选项一致；异选项唤醒按 AgentOptionsConflict 降级为不唤醒。
#[tokio::test]
async fn sdv_team_wake_leader_via_facade_options_and_conflict_degrade() {
    let assembly = KernelAssembly::text_only(vec![
        text_round("leader first"),
        text_round("wake one"),
        text_round("wake two"),
    ])
    .await;
    let harness = CoordHarness::new(&assembly, true, CoordTasks::disabled());
    let archive = MemoryArchive::new();
    let mailbox = MemoryMailbox::new();
    archive.insert(manifest("alpha", "leader-session", Vec::new()));
    let (lifecycle, _ledger, _identity) = harness.team(archive.clone(), mailbox.clone());

    // leader 首轮由宿主装配（主会话选项，source 未声明）：主会话的代理标识
    // 就是档案里的 leader_id（与 leader_options 的 agent_id 同源）。
    let mut host_options = AgentOptions::new("leader-agent".into(), "assistant");
    host_options.presenter.model = Some(script_model());
    let receipt = harness
        .facade
        .run_agent(request("leader-session", "leader first", host_options))
        .await
        .expect("leader first");
    let leader = SessionId::from("leader-session");
    harness
        .facade
        .wait_submission(&leader, &receipt.submission_id)
        .await
        .expect("wait first");

    // 协调器登记的冻结 leader 选项（与 lifecycle::leader_options 同形）。
    let leader_options = AgentOptions {
        agent_id: "leader-agent".into(),
        parent_agent_id: None,
        agent_name: "team-lead".to_owned(),
        agent_type: "teammate".to_owned(),
        agent_kind: None,
        system_prompt: TEAM_SYSTEM_PROMPT.to_owned(),
        extras: [
            (
                "codeagent.team.name".to_owned(),
                Value::String("alpha".to_owned()),
            ),
            (
                "codeagent.team.member".to_owned(),
                Value::String(String::new()),
            ),
            ("codeagent.team.color".to_owned(), Value::Null),
            (
                "codeagent.team.role".to_owned(),
                Value::String("leader".to_owned()),
            ),
        ]
        .into_iter()
        .collect(),
        presenter: Default::default(),
        source: "team".to_owned(),
    };
    lifecycle.set_leader_options("alpha", leader_options.clone());
    mailbox
        .append(
            "alpha",
            "leader",
            "alice",
            NewMailboxEntry {
                sender: "alice".to_owned(),
                recipient: "leader".to_owned(),
                body: None,
                structured: Some(StructuredMessage::IdleReport {
                    reason: IdleReason::TurnFinished,
                    completion: CompletionStatus::Completed,
                    failure_reason: None,
                    task_id: None,
                    last_turn_summary: Some("done".to_owned()),
                }),
                request_id: None,
                expires_at: None,
            },
        )
        .await
        .expect("append report");

    // 第一次唤醒：宿主首轮身份与冻结选项按合并规则对齐（主会话非本层装配，
    // 身份字段刷新），受理成功。
    assert!(
        lifecycle
            .wake_leader("alpha", leader_options.clone(), "wake")
            .await
            .expect("wake one")
    );
    wait_until(
        || {
            harness
                .facade
                .status(&leader)
                .is_ok_and(|s| s.agent_state.status == VisibilityStatus::Idle)
        },
        "wake one did not terminate",
    )
    .await;
    // 第二次唤醒：实例已是团队身份，同选项逐字段一致，受理成功。
    assert!(
        lifecycle
            .wake_leader("alpha", leader_options.clone(), "wake again")
            .await
            .expect("wake two")
    );
    wait_until(
        || {
            harness
                .facade
                .status(&leader)
                .is_ok_and(|s| s.agent_state.status == VisibilityStatus::Idle)
        },
        "wake two did not terminate",
    )
    .await;
    assert_eq!(assembly.sends.load(Ordering::SeqCst), 3);
    // 异选项唤醒：extras 冻结键改写 → AgentOptionsConflict → 降级为不唤醒。
    let mut conflicting = leader_options.clone();
    conflicting.extras.insert(
        "codeagent.team.member".to_owned(),
        Value::String("intruder".to_owned()),
    );
    assert!(
        !lifecycle
            .wake_leader("alpha", conflicting, "wake conflict")
            .await
            .expect("degrade")
    );
    assert_eq!(
        assembly.sends.load(Ordering::SeqCst),
        3,
        "conflicting wake never enters the kernel"
    );
    lifecycle.drain_rounds().await;
    harness.drain_background().await;
    assembly.retire().await;
}

/// 后台子代理取消收束：abort 受理后内核按真实终态结算（Interrupted），
/// 不双执行；台账与任务按报告投影，不伪造 CancelledBeforeStart。
#[tokio::test]
async fn sdv_background_abort_converges_without_double_execution() {
    let assembly = KernelAssembly::gated_text(text_round("echo: gated")).await;
    let harness = CoordHarness::new(&assembly, true, CoordTasks::available(harness_root()));
    let result = harness
        .dispatch(plan("child-abort", SubagentForm::Background, "long task"))
        .await
        .expect("background accepted");
    let DispatchResult::Background(background) = result else {
        panic!("expected background result");
    };
    let record = harness
        .results
        .record(
            &SessionId::from(PARENT_SESSION),
            &AgentId::from("child-abort"),
        )
        .await
        .expect("record");
    let submission = record.submission_id.clone().expect("submission");
    // 等模型流开始（活体 Run），再取消。
    wait_until(
        || assembly.sends.load(Ordering::SeqCst) > 0,
        "model stream did not start",
    )
    .await;
    let session = SessionId::from("child-abort");
    let abort = harness.facade.abort(&session).await.expect("abort");
    assert_eq!(abort.disposition, AbortDisposition::Accepted);
    let report = harness
        .facade
        .wait_submission(&session, &SubmissionId::from(submission))
        .await
        .expect("wait");
    let SubmissionOutcome::Executed(run) = &report.outcome else {
        panic!("expected Executed, got {:?}", report.outcome);
    };
    assert_eq!(run.outcome, LoopOutcome::Interrupted);
    assert!(report.abort_requested);
    assert_eq!(
        assembly.sends.load(Ordering::SeqCst),
        1,
        "no re-execution after cancel"
    );
    // 台账与任务按报告投影：Interrupted → Failed（执行了但没跑成）。
    wait_until(
        || !harness.tasks.finishes().is_empty(),
        "task did not settle",
    )
    .await;
    assert_eq!(
        harness.tasks.finishes()[0].1.status,
        subagent_contracts::ports::TaskTerminalStatus::Failed
    );
    let record = harness
        .results
        .record(
            &SessionId::from(PARENT_SESSION),
            &AgentId::from("child-abort"),
        )
        .await
        .expect("record after settle");
    assert_eq!(record.status, SubagentStatus::Failed);
    if let Some(gate) = &assembly.gate {
        gate.notify_waiters();
    }
    harness.drain_background().await;
    assembly.retire().await;
}

/// 团队成员等待人工审批时取消：facade 经 resume 让内核按持久取消请求收束，
/// 成员轮次结算为 failed（不是未执行），名册回 idle，不双执行。
#[tokio::test]
async fn sdv_team_member_parked_abort_converges_via_resume() {
    let tools = [(
        "tool-a",
        tool_execution_contracts::ToolExecutionMode::Exclusive,
    )];
    let assembly = KernelAssembly::with_tools(
        vec![
            tool_round(
                "need approval",
                &[("call-a", "tool-a", serde_json::json!({"x":1}))],
            ),
            text_round("after approval"),
        ],
        &tools,
        codeagent_plugin_authorization_and_approval::gateway::RiskLevel::High,
    )
    .await;
    let harness = CoordHarness::new(&assembly, true, CoordTasks::available(harness_root()));
    let archive = MemoryArchive::new();
    let mailbox = MemoryMailbox::new();
    let mut row = member("m-1", "alice", "member-alice", None);
    row.status = MemberStatus::Running;
    archive.insert(manifest("alpha", "leader-session", vec![row.clone()]));
    let (lifecycle, _ledger, _identity) = harness.team(archive.clone(), mailbox.clone());
    lifecycle
        .spawn(SpawnMember {
            team_name: "alpha".to_owned(),
            member: row,
            task_prompt: "risky task".to_owned(),
            caller_session: SessionId::from("leader-session"),
            caller_agent: AgentId::from("leader-agent"),
        })
        .await
        .expect("spawn");
    let session = SessionId::from("member-alice");
    let (_, run) = harness
        .facade
        .identity()
        .current(&session)
        .expect("identity")
        .expect("registered");
    // 等待进入审批等待状态。
    let adapter = std::sync::Arc::clone(harness.facade.host_adapter());
    wait_until(
        || {
            let adapter = std::sync::Arc::clone(&adapter);
            let run = run.clone();
            futures_util::future::FutureExt::now_or_never(
                async move { adapter.snapshot(run).await },
            )
            .is_some_and(|snapshot| snapshot.is_ok_and(|s| s.state == RunState::WaitingExternal))
        },
        "run did not park at approval",
    )
    .await;
    let abort = harness.facade.abort(&session).await.expect("abort");
    assert_eq!(abort.disposition, AbortDisposition::Accepted);
    // 结算：名册回 idle，汇报 failed（执行了但被中断，不是未执行）。
    wait_until(
        || {
            archive
                .get("alpha")
                .and_then(|m| m.members.first().map(|member| member.status))
                == Some(MemberStatus::Idle)
        },
        "parked member round did not settle",
    )
    .await;
    let entries = mailbox.entries();
    assert_eq!(entries.len(), 1);
    let Some(StructuredMessage::IdleReport {
        completion,
        failure_reason,
        ..
    }) = &entries[0].structured
    else {
        panic!("expected idle report");
    };
    assert_eq!(*completion, CompletionStatus::Failed);
    assert!(failure_reason.is_some());
    assert_eq!(
        harness.tasks.finishes()[0].1.status,
        subagent_contracts::ports::TaskTerminalStatus::Failed
    );
    assert_eq!(
        assembly.sends.load(Ordering::SeqCst),
        1,
        "no double execution"
    );
    lifecycle.drain_rounds().await;
    harness.drain_background().await;
    assembly.retire().await;
}

/// 任务输出根目录（临时；本批用例不落盘输出内容）。
fn harness_root() -> std::path::PathBuf {
    std::env::temp_dir().join("pr9-coordination-sdv")
}
