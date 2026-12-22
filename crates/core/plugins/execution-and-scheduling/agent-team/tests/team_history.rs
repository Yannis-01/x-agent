//! 团队任务历史：JSONL 追加、按终态读取与保留期清理。

mod support;

use chrono::{Duration, Utc};
use codeagent_plugin_agent_team::team::{TaskHistoryLayer, TaskHistoryOutcome, TaskHistoryRecord};
use core_contracts::CancellationToken;
use support::member::{MEMBER, MemberHarness, TEAM};
use support::team::TeamHarness;

/// 一条历史记录。
fn record(
    team_name: &str,
    submission: &str,
    finished_at: chrono::DateTime<Utc>,
) -> TaskHistoryRecord {
    TaskHistoryRecord {
        team_name: team_name.to_owned(),
        member_name: "explorer".to_owned(),
        task_id: Some("task-1".to_owned()),
        submission_id: submission.to_owned(),
        started_at: finished_at - Duration::minutes(1),
        finished_at,
        outcome: TaskHistoryOutcome::Completed,
    }
}

#[tokio::test]
async fn task_history_appends_and_prunes_expired_entries() {
    let harness = TeamHarness::new();
    harness.create_team("alpha");
    let layer = TaskHistoryLayer::new(
        harness.fs_service(),
        harness.paths().clone(),
        CancellationToken::new(),
    );
    let now = Utc::now();
    layer
        .record(&record("alpha", "old", now - Duration::days(40)))
        .await
        .expect("the old record is appended");
    layer
        .record(&record("alpha", "new", now))
        .await
        .expect("the new record is appended");

    let entries = layer.read("alpha").await.expect("the history is readable");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[1].submission_id, "new");

    layer
        .prune("alpha", now - Duration::days(30))
        .await
        .expect("expired entries are pruned");
    let entries = layer.read("alpha").await.expect("the history is readable");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].submission_id, "new");
}

#[tokio::test]
async fn a_settled_round_appends_one_history_entry() {
    let harness = MemberHarness::new();
    harness.seed().await;
    harness.spawn().await.expect("the member round is accepted");
    harness.settle().await;

    let entries = harness
        .history()
        .read(TEAM)
        .await
        .expect("the task history is readable");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].member_name, MEMBER);
    assert_eq!(entries[0].outcome, TaskHistoryOutcome::Completed);
    assert!(entries[0].task_id.is_some());
}

#[tokio::test]
async fn an_empty_team_has_no_history() {
    let harness = TeamHarness::new();
    harness.create_team("alpha");
    let layer = TaskHistoryLayer::new(
        harness.fs_service(),
        harness.paths().clone(),
        CancellationToken::new(),
    );
    assert!(
        layer
            .read("alpha")
            .await
            .expect("the history is readable")
            .is_empty()
    );
    layer
        .prune("alpha", Utc::now())
        .await
        .expect("pruning a missing history is a no-op");
}
