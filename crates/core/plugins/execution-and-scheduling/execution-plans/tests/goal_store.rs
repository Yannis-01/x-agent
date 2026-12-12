//! goal 持久化的集成测试入口：`GoalStore` 在会话元数据上的读写、重读确认与错误映射。

#[path = "support/mod.rs"]
mod support;

use codeagent_plugin_execution_plans::goal::store::{GoalStore, PendingReplacement, StoreError};
use context_management_contracts::transcript::transcript::GoalCheckpointPolicy;
use serde_json::json;
use support::{FakeSessionMeta, meta_service, sample_goal, sample_goal_with_status};

use codeagent_plugin_execution_plans::goal::state::GoalStatus;

/// 写入方插件名与两个字段名（设计 5.5 节）。
const PLUGIN: &str = "goal";
const GOAL_KEY: &str = "thread_goal";
const PENDING_KEY: &str = "pending_goal_replacement";

fn store_with(meta: FakeSessionMeta) -> GoalStore {
    GoalStore::new(meta_service(meta))
}

#[tokio::test]
async fn a_saved_goal_is_read_back_with_the_same_revision() {
    let meta = FakeSessionMeta::new();
    let store = store_with(meta.clone());
    let mut goal = sample_goal();
    goal.revision = 3;
    store.save(&"s".into(), &goal).await.unwrap();
    assert_eq!(store.load(&"s".into()).await.unwrap().unwrap().revision, 3);
    assert_eq!(meta.value(PLUGIN, GOAL_KEY).unwrap()["revision"], json!(3));
}

#[tokio::test]
async fn a_write_that_was_overwritten_is_reported() {
    let meta = FakeSessionMeta::new();
    meta.overwrite_on_next_write(json!({"revision": 99}));
    let store = store_with(meta.clone());
    let mut goal = sample_goal();
    goal.revision = 2;
    let error = store.save(&"s".into(), &goal).await.unwrap_err();
    assert!(matches!(error, StoreError::Overwritten));
}

#[tokio::test]
async fn a_closed_session_is_reported_as_not_active() {
    let meta = FakeSessionMeta::new();
    meta.close();
    let store = store_with(meta);
    let mut goal = sample_goal();
    goal.revision = 2;
    assert!(matches!(
        store.save(&"s".into(), &goal).await.unwrap_err(),
        StoreError::NotActive
    ));
}

#[tokio::test]
async fn a_rejected_write_is_reported_as_rejected() {
    let meta = FakeSessionMeta::new();
    meta.refuse_writes();
    let store = store_with(meta.clone());
    assert!(matches!(
        store.save(&"s".into(), &sample_goal()).await.unwrap_err(),
        StoreError::Rejected
    ));
    // 被拒绝的写入没有落盘。
    assert!(meta.value(PLUGIN, GOAL_KEY).is_none());
}

#[tokio::test]
async fn loading_a_session_without_a_goal_returns_none() {
    let store = store_with(FakeSessionMeta::new());
    assert!(store.load(&"s".into()).await.unwrap().is_none());
    assert!(store.load_pending(&"s".into()).await.unwrap().is_none());
}

#[tokio::test]
async fn loading_a_value_that_is_not_a_goal_is_unreadable() {
    let meta = FakeSessionMeta::new().with_goal(&json!({"objective": "缺了其余字段"}));
    let store = store_with(meta);
    assert!(matches!(
        store.load(&"s".into()).await.unwrap_err(),
        StoreError::Unreadable
    ));
}

#[tokio::test]
async fn loading_a_pending_record_that_does_not_parse_is_unreadable() {
    let meta = FakeSessionMeta::new();
    meta.insert(PLUGIN, PENDING_KEY, json!("not a record"));
    let store = store_with(meta);
    assert!(matches!(
        store.load_pending(&"s".into()).await.unwrap_err(),
        StoreError::Unreadable
    ));
}

#[tokio::test]
async fn a_goal_is_read_back_with_every_field() {
    let store = store_with(FakeSessionMeta::new());
    let mut goal = sample_goal_with_status(GoalStatus::Paused);
    goal.revision = 4;
    goal.objective = "分三个阶段完成迁移".into();
    goal.checkpoint_policy = Some(GoalCheckpointPolicy {
        stage_boundary_pause: true,
        source: "objective".into(),
    });
    goal.pause_reason = Some("只在进程内".into());
    goal.idle_rounds = 3;
    store.save(&"s".into(), &goal).await.unwrap();
    let loaded = store
        .load(&"s".into())
        .await
        .unwrap()
        .expect("the goal is stored");
    // 两个进程内字段不持久化，读回后是默认值；其余字段原样读回。
    goal.pause_reason = None;
    goal.idle_rounds = 0;
    assert_eq!(loaded, goal);
}

#[tokio::test]
async fn goals_of_different_sessions_do_not_interfere() {
    let meta = FakeSessionMeta::new();
    let store = store_with(meta.clone());
    let mut first = sample_goal();
    first.objective = "第一个会话的目标".into();
    store.save(&"a".into(), &first).await.unwrap();
    let mut second = sample_goal();
    second.objective = "第二个会话的目标".into();
    store.save(&"b".into(), &second).await.unwrap();
    assert_eq!(
        store.load(&"a".into()).await.unwrap().unwrap().objective,
        "第一个会话的目标"
    );
    assert_eq!(
        store.load(&"b".into()).await.unwrap().unwrap().objective,
        "第二个会话的目标"
    );
    assert!(store.load(&"c".into()).await.unwrap().is_none());
}

#[tokio::test]
async fn a_value_that_is_json_null_reads_as_no_record() {
    // 元数据接口用“键不存在”表示已删除。值是 JSON 的 `null` 时同样当作没有记录，不是解析失败。
    let meta = FakeSessionMeta::new();
    meta.insert(PLUGIN, GOAL_KEY, json!(null));
    meta.insert(PLUGIN, PENDING_KEY, json!(null));
    let store = store_with(meta);
    assert!(store.load(&"s".into()).await.unwrap().is_none());
    assert!(store.load_pending(&"s".into()).await.unwrap().is_none());
}

#[tokio::test]
async fn a_pending_replacement_is_saved_and_loaded() {
    let meta = FakeSessionMeta::new();
    let store = store_with(meta.clone());
    let pending = PendingReplacement {
        existing_goal_id: "g1".into(),
        objective: "新目标".into(),
        token_budget: Some(500),
        checkpoint_policy: Some(GoalCheckpointPolicy {
            stage_boundary_pause: true,
            source: "objective".into(),
        }),
    };
    store.save_pending(&"s".into(), &pending).await.unwrap();
    let loaded = store.load_pending(&"s".into()).await.unwrap().unwrap();
    assert_eq!(loaded.existing_goal_id, "g1");
    assert_eq!(loaded.objective, "新目标");
    assert_eq!(loaded.token_budget, Some(500));
    let policy = loaded.checkpoint_policy.expect("the policy is stored");
    assert!(policy.stage_boundary_pause);
    assert_eq!(policy.source, "objective");
}

#[tokio::test]
async fn a_new_pending_replacement_replaces_the_previous_one() {
    let store = store_with(FakeSessionMeta::new());
    let first = PendingReplacement {
        existing_goal_id: "g1".into(),
        objective: "第一个新目标".into(),
        token_budget: None,
        checkpoint_policy: None,
    };
    store.save_pending(&"s".into(), &first).await.unwrap();
    let second = PendingReplacement {
        existing_goal_id: "g1".into(),
        objective: "第二个新目标".into(),
        token_budget: None,
        checkpoint_policy: None,
    };
    store.save_pending(&"s".into(), &second).await.unwrap();
    assert_eq!(
        store
            .load_pending(&"s".into())
            .await
            .unwrap()
            .unwrap()
            .objective,
        "第二个新目标"
    );
}

#[tokio::test]
async fn clearing_removes_the_goal_and_the_pending_replacement() {
    let meta = FakeSessionMeta::new();
    let store = store_with(meta.clone());
    store.save(&"s".into(), &sample_goal()).await.unwrap();
    store
        .save_pending(
            &"s".into(),
            &PendingReplacement {
                existing_goal_id: "g1".into(),
                objective: "新目标".into(),
                token_budget: None,
                checkpoint_policy: None,
            },
        )
        .await
        .unwrap();
    store.clear(&"s".into()).await.unwrap();
    assert!(store.load(&"s".into()).await.unwrap().is_none());
    assert!(store.load_pending(&"s".into()).await.unwrap().is_none());
    assert!(meta.value(PLUGIN, GOAL_KEY).is_none());
    assert!(meta.value(PLUGIN, PENDING_KEY).is_none());
}

#[tokio::test]
async fn clearing_a_session_without_a_goal_succeeds() {
    let store = store_with(FakeSessionMeta::new());
    store.clear(&"s".into()).await.unwrap();
}

#[tokio::test]
async fn clearing_a_closed_session_is_reported_as_not_active() {
    let meta = FakeSessionMeta::new();
    meta.close();
    let store = store_with(meta);
    assert!(matches!(
        store.clear(&"s".into()).await.unwrap_err(),
        StoreError::NotActive
    ));
}

#[tokio::test]
async fn a_closed_session_can_still_be_read() {
    // 读取不要求会话活跃（元数据接口的约定）。
    let meta = FakeSessionMeta::new();
    let store = store_with(meta.clone());
    store.save(&"s".into(), &sample_goal()).await.unwrap();
    meta.close();
    assert!(store.load(&"s".into()).await.unwrap().is_some());
}

#[tokio::test]
async fn saving_a_goal_that_is_already_stored_at_another_revision_does_not_overwrite_it() {
    // 重读确认发现值不是刚写入的：这次保存按“被覆盖”报告。
    let meta = FakeSessionMeta::new();
    let store = store_with(meta.clone());
    store.save(&"s".into(), &sample_goal()).await.unwrap();
    meta.overwrite_on_next_write(json!({"revision": 7}));
    let mut next = sample_goal();
    next.revision = 2;
    assert!(matches!(
        store.save(&"s".into(), &next).await.unwrap_err(),
        StoreError::Overwritten
    ));
    assert_eq!(meta.value(PLUGIN, GOAL_KEY).unwrap()["revision"], json!(7));
}
