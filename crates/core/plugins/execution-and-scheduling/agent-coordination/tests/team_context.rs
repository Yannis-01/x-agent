//! 装配用的团队上下文求值来源：按 leader 会话读真实档案，把名册与运行时状态合并成附件载荷。
//!
//! 用例把求值来源装在真实的临时目录上（档案是真的），只把运行时换成替身；断言落在"产出的载荷"
//! 与"缓存的共享"上。静态段本身的行为见 `tests/unit/team/attachments/`，这里覆盖的是生产实现
//! （[`CoordinatorTeamContext`]）——它异步求值、同步读缓存，两个入口必须看到同一份缓存。

mod support;

use std::sync::Arc;

use agent_coordination_contracts::AgentCoordinationError;
use agent_runtime_contracts::execution_and_scheduling::{AgentError, VisibilityStatus};
use codeagent_plugin_agent_coordination::team::{
    CoordinatorTeamContext, TeamContextAttachment, TeamContextCache, TeamContextSource,
};
use core_contracts::SessionId;
use support::coordinator::{CoordinatorHarness, LEADER_SESSION, TEAM};
use support::fake_services::agent_runtime_service;

/// 第一个成员的识别色：色板按派生顺序轮转。
const FIRST_COLOR: &str = "#ef4444";

/// 在给定协调器装配上装出一份真实的求值来源与它自己的缓存。
fn source_of(harness: &CoordinatorHarness) -> (CoordinatorTeamContext, Arc<TeamContextCache>) {
    let cache = Arc::new(TeamContextCache::new());
    let source = CoordinatorTeamContext::new(
        harness.archive(),
        Arc::new(agent_runtime_service(harness.runtime.clone())),
        cache.clone(),
    );
    (source, cache)
}

#[tokio::test]
async fn the_leader_session_evaluates_into_a_rendered_roster() {
    let harness = CoordinatorHarness::new();
    harness.create_team(TEAM, None).await.expect("a team");
    // 成员派生会建会话并受理一轮；运行中的成员对外是 Busy。
    harness.runtime.hold_waits();
    harness.runtime.script_status(VisibilityStatus::Busy);
    harness
        .create_member("explorer", "explore the repository")
        .await
        .expect("a member");
    let (source, _cache) = source_of(&harness);

    let payload = source
        .team_context(&SessionId::from(LEADER_SESSION))
        .await
        .expect("the archive and the runtime answer")
        .expect("the session leads a team");

    assert_eq!(payload.team_name, TEAM);
    assert_eq!(
        payload.member_lines,
        vec![format!("- explorer ({FIRST_COLOR}, running)")],
        "the roster line carries the colour and the observed status"
    );
}

#[tokio::test]
async fn a_session_without_a_team_evaluates_to_nothing() {
    let harness = CoordinatorHarness::new();
    harness.create_team(TEAM, None).await.expect("a team");
    let (source, _cache) = source_of(&harness);

    assert!(
        source
            .team_context(&SessionId::from("another-session"))
            .await
            .expect("the archive answers")
            .is_none(),
        "only the leader session of a team gets a team context"
    );
}

#[tokio::test]
async fn an_absent_runtime_instance_falls_back_to_the_archived_status() {
    let harness = CoordinatorHarness::new();
    harness.create_team(TEAM, None).await.expect("a team");
    harness.runtime.hold_waits();
    harness
        .create_member("explorer", "explore the repository")
        .await
        .expect("a member");
    // 进程重启后成员实例不在：求值退回档案状态，而不是把整段上下文判成失败。
    harness.runtime.fail_status(AgentError::NotFound);
    let (source, _cache) = source_of(&harness);

    let payload = source
        .team_context(&SessionId::from(LEADER_SESSION))
        .await
        .expect("a missing instance is not a failure")
        .expect("the session still leads the team");
    assert_eq!(
        payload.member_lines,
        vec![format!("- explorer ({FIRST_COLOR}, running)")],
        "the archived status is used when the instance is gone"
    );
}

#[tokio::test]
async fn a_runtime_read_failure_is_reported_instead_of_an_empty_team() {
    let harness = CoordinatorHarness::new();
    harness.create_team(TEAM, None).await.expect("a team");
    harness.runtime.hold_waits();
    harness
        .create_member("explorer", "explore the repository")
        .await
        .expect("a member");
    harness.runtime.fail_status(AgentError::WorkerFaulted);
    let (source, _cache) = source_of(&harness);

    let error = source
        .team_context(&SessionId::from(LEADER_SESSION))
        .await
        .expect_err("a real runtime failure is not hidden");
    assert!(
        matches!(error, AgentCoordinationError::Runtime { .. }),
        "the runtime failure keeps its family: {error:?}"
    );
}

#[tokio::test]
async fn the_snapshot_reads_the_cache_it_shares_with_the_coordinator() {
    let harness = CoordinatorHarness::new();
    harness.create_team(TEAM, None).await.expect("a team");
    let (source, cache) = source_of(&harness);
    let session = SessionId::from(LEADER_SESSION);
    assert!(
        source.snapshot(&session).is_none(),
        "an empty cache yields no attachment"
    );

    cache.set(
        session.clone(),
        TeamContextAttachment {
            team_name: "stale".to_owned(),
            member_lines: Vec::new(),
        },
    );
    assert_eq!(
        source.snapshot(&session).map(|payload| payload.team_name),
        Some("stale".to_owned()),
        "the snapshot reads the shared cache as-is"
    );

    // 协调器一侧的刷新写的是同一份缓存：静态段读到的就是它写进去的。
    cache
        .refresh(&source, &session)
        .await
        .expect("the evaluator answers");
    assert_eq!(
        source.snapshot(&session).map(|payload| payload.team_name),
        Some(TEAM.to_owned()),
        "refreshing through the cache rewrites the snapshot in place"
    );
}
