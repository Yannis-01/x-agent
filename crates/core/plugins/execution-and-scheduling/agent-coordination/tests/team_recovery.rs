//! 孤儿回收在**真实档案层**上的契约级行为：损坏的档案被读成 `Unreadable` 且字节不变、过期的
//! 孤儿被整目录删除、保留期内与当前会话名下的团队保持原样。
//!
//! 用例走真实的档案层（临时目录上的真实 `team.json`）与真实的目录删除，只把运行时换成替身：本
//! 组团队都没有在册成员，因此不会查询成员状态（成员状态的真值表见
//! `tests/unit/team/recovery/tests.rs`）。

mod support;

use std::sync::Arc;

use chrono::{Duration, Utc};
use core_contracts::SessionId;

use codeagent_plugin_agent_coordination::team::{OrphanSweeper, RetainReason, TeamArchive};
use support::fake_services::{FakeAgentRuntime, agent_runtime_service};
use support::team::TeamHarness;

/// 用例里的回收保留期（天）。
const RETENTION_DAYS: u64 = 7;

/// 用本装配的真实档案层与目录布局构造回收器；运行时替身在本组用例里不会被查询。
fn sweeper(harness: &TeamHarness) -> OrphanSweeper {
    OrphanSweeper::new(
        harness.archive_service(),
        harness.paths().clone(),
        Arc::new(agent_runtime_service(FakeAgentRuntime::new())),
        RETENTION_DAYS,
    )
}

#[tokio::test]
async fn an_old_orphan_is_removed_while_corrupt_and_fresh_teams_stay() {
    let harness = TeamHarness::new();
    let archive = harness.archive_service();

    // 30 天前创建、leader 不是当前会话、没有成员 → 四条都成立，可删。
    let mut old = harness.manifest("old-team", 0);
    old.created_at = Utc::now() - Duration::days(30);
    archive
        .save(old, 0)
        .await
        .expect("the temporary directory accepts the archive");
    // 刚建出来：保留期内，保留。
    let fresh = harness.manifest("fresh-team", 0);
    archive
        .save(fresh, 0)
        .await
        .expect("the temporary directory accepts the archive");
    // 损坏的档案：保留原件，绝不删除。
    harness.write_manifest_raw("broken", "{not json");
    let broken_before = harness.manifest_text("broken");

    let sweeper = sweeper(&harness);
    let deleted = sweeper
        .sweep(&SessionId::from("current-session"))
        .await
        .expect("the sweep reads the real team root");

    assert_eq!(deleted, vec!["old-team".to_owned()]);
    assert!(
        !harness.paths().team_dir("old-team").exists(),
        "the whole team directory is gone"
    );
    assert!(
        harness.paths().team_dir("fresh-team").exists(),
        "a team inside the retention window is untouched"
    );
    assert_eq!(
        harness.manifest_text("broken"),
        broken_before,
        "the corrupt archive is left byte-for-byte intact"
    );

    let retained = sweeper.retained();
    let reason = |team_name: &str| {
        retained
            .iter()
            .find(|entry| entry.team_name == team_name)
            .map(|entry| entry.reason)
    };
    assert_eq!(reason("fresh-team"), Some(RetainReason::WithinRetention));
    assert_eq!(reason("broken"), Some(RetainReason::Unreadable));
}

#[tokio::test]
async fn a_team_owned_by_the_current_session_is_never_removed() {
    let harness = TeamHarness::new();
    let archive = harness.archive_service();

    let mut team = harness.manifest("owned-team", 0);
    team.created_at = Utc::now() - Duration::days(30);
    // 档案里的 leader 会话就是发起回收的会话本身。
    team.leader_session = Some(SessionId::from("current-session"));
    archive
        .save(team, 0)
        .await
        .expect("the temporary directory accepts the archive");

    let sweeper = sweeper(&harness);
    let deleted = sweeper
        .sweep(&SessionId::from("current-session"))
        .await
        .expect("the sweep reads the real team root");

    assert!(deleted.is_empty(), "the current session's team is retained");
    assert!(harness.paths().team_dir("owned-team").exists());
    assert!(sweeper.retained().iter().any(
        |entry| entry.team_name == "owned-team" && entry.reason == RetainReason::CurrentSession
    ));
}

#[tokio::test]
async fn a_sweep_before_the_first_team_is_not_an_error() {
    let harness = TeamHarness::new();

    let deleted = sweeper(&harness)
        .sweep(&SessionId::from("current-session"))
        .await
        .expect("a missing team root is an empty sweep");

    assert!(deleted.is_empty());
    assert!(harness.archive().scan().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_directory_without_a_manifest_is_not_a_team() {
    let harness = TeamHarness::new();
    // 有人（手工调试或半成品残留）在团队根目录里建了一个没有 `team.json` 的目录。
    let stray = harness.paths().team_dir("stray");
    std::fs::create_dir_all(&stray).expect("the temporary directory accepts a stray directory");

    let sweeper = sweeper(&harness);
    let deleted = sweeper
        .sweep(&SessionId::from("current-session"))
        .await
        .expect("the sweep reads the real team root");

    assert!(
        deleted.is_empty(),
        "a stray directory is not an orphan team"
    );
    assert!(
        sweeper.retained().is_empty(),
        "a stray directory is not reported as a retained team either"
    );
    assert!(
        stray.exists(),
        "releasing a stray directory is an operator action, not a sweep action"
    );
}

/// Restart recovery detaches old in-process executions, not their team or history.
#[tokio::test]
async fn restart_reconciles_confirmed_orphans_once_and_preserves_live_and_external_members() {
    use agent_coordination_contracts::team::{MemberStatus, TeamBackend};
    use agent_runtime_contracts::execution_and_scheduling::{AgentError, VisibilityStatus};
    let h = TeamHarness::new();
    let store = h.archive();
    let mut manifest = h.manifest_with_member("recover", 0, "busy");
    manifest.members.push(h.member("awaiting"));
    manifest.members.push(h.member("external"));
    manifest.members[0].status = MemberStatus::Running;
    manifest.members[1].status = MemberStatus::ShutdownRequested;
    manifest.members[2].backend = TeamBackend::Tmux;
    manifest.members[2].status = MemberStatus::Running;
    let saved = store.save(manifest, 0).await.unwrap();
    h.write_manifest_raw("corrupt", "{invalid");
    let session = h.paths().team_dir("recover").join("mailbox.keep");
    std::fs::write(&session, "do not remove").unwrap();
    let fake = FakeAgentRuntime::new();
    fake.script_status(VisibilityStatus::RequiresAction);
    let runtime = agent_runtime_service(fake.clone());
    assert_eq!(
        store
            .reconcile_in_process_members(&runtime, |_| false)
            .await
            .unwrap(),
        0
    );
    fake.fail_status(AgentError::RuntimeClosed);
    assert_eq!(
        store
            .reconcile_in_process_members(&runtime, |_| false)
            .await
            .unwrap(),
        0
    );
    assert_eq!(store.load("recover").await.unwrap(), saved);
    fake.fail_status(AgentError::NotFound);
    assert_eq!(
        store
            .reconcile_in_process_members(&runtime, |_| true)
            .await
            .unwrap(),
        0
    );
    assert_eq!(store.load("recover").await.unwrap(), saved);
    fake.fail_status(AgentError::NotFound);
    assert_eq!(
        store
            .reconcile_in_process_members(&runtime, |_| false)
            .await
            .unwrap(),
        1
    );
    let first = store.load("recover").await.unwrap();
    assert_eq!(first.members[0].status, MemberStatus::Idle);
    assert_eq!(first.members[1], saved.members[1]);
    assert_eq!(first.members[2], saved.members[2]);
    fake.fail_status(AgentError::Disposed);
    assert_eq!(
        store
            .reconcile_in_process_members(&runtime, |_| false)
            .await
            .unwrap(),
        1
    );
    let second = store.load("recover").await.unwrap();
    assert_eq!(second.revision, saved.revision + 2);
    assert_eq!(second.members[1].status, MemberStatus::Idle);
    assert_eq!(second.members[2], saved.members[2]);
    assert_eq!(
        store
            .reconcile_in_process_members(&runtime, |_| false)
            .await
            .unwrap(),
        0
    );
    assert_eq!(store.load("recover").await.unwrap(), second);
    assert_eq!(h.manifest_text("corrupt"), "{invalid");
    assert_eq!(std::fs::read_to_string(session).unwrap(), "do not remove");
}
