//! 跨重启台账存储层的单元测试：文件布局、往返、投影、淘汰与损坏文件。
//!
//! 台账落在父会话的会话数据目录下（`{session_data_dir(父会话)}/subagents/agent-<id>.ledger.json`），
//! 因此每个用例都带一个替身会话：数据目录由它回答 `{临时根}/projects/{会话标识}`，与真实宿主
//! 同形。布局断言因此可以写到"文件真的在哪个目录、叫什么名字"。

#[path = "../../../../support/fake_services.rs"]
#[allow(dead_code)]
mod fake_services;

use agent_runtime_contracts::execution_and_scheduling::AgentPresenter;
use std::collections::HashSet;

use chrono::{Duration as ChronoDuration, Utc};
use fs_contracts::FileSystemService;
use subagent_contracts::subagent::{CallerContext, DispatchInput, SubagentForm};
use tempfile::TempDir;

use super::*;
use crate::subagent::types::{DispatchPlan, DispatchRecord};
use fake_services::{DiskFileStore, FakeSession, session_service};

/// 替身会话回答的项目目录名：会话数据目录是它下面的 `{会话标识}`。
const PROJECT_ROOT: &str = "projects";

/// 构造一个使用临时目录的存储层；返回目录句柄，调用方须让它存活到用例结束。
fn store() -> (TempDir, Arc<LedgerStoreLayer>) {
    let dir = TempDir::new().expect("a temporary directory");
    let session = FakeSession::with_data_root(dir.path().join(PROJECT_ROOT));
    let layer = Arc::new(LedgerStoreLayer::new(
        Arc::new(FileSystemService::new(DiskFileStore::new())),
        Arc::new(session_service(session)),
        core_contracts::CancellationToken::new(),
    ));
    (dir, layer)
}

/// 某个父会话的台账目录：`{临时根}/projects/{父会话}/subagents`。
fn subagents_dir(dir: &TempDir, parent: &str) -> PathBuf {
    dir.path()
        .join(PROJECT_ROOT)
        .join(parent)
        .join(SUBAGENTS_DIR)
}

/// 构造一条记录。
fn record(
    agent_id: &str,
    parent_session: &str,
    status: SubagentStatus,
    updated_at: DateTime<Utc>,
) -> DispatchRecord {
    DispatchRecord {
        plan: DispatchPlan {
            agent_id: AgentId::from(agent_id),
            caller: CallerContext {
                session_id: SessionId::from(parent_session),
                agent_id: AgentId::from("lead"),
                agent_type: None,
            },
            parent_session_id: SessionId::from(parent_session),
            parent_agent_id: Some(AgentId::from("lead")),
            depth: 2,
            form: SubagentForm::Sync,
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
        },
        status,
        terminating: false,
        submission_id: Some("sub-1".to_owned()),
        task_id: None,
        summary: Some("summary".to_owned()),
        error_type: None,
        created_at: updated_at,
        updated_at,
        terminal_at: is_terminal(status).then_some(updated_at),
    }
}

#[tokio::test]
async fn a_record_round_trips_without_persisting_prompts() {
    let (dir, store) = store();
    let original = record("agent-1", "parent", SubagentStatus::Failed, Utc::now());
    store.write(&original).await.expect("the record is written");

    // 文件落在**父会话**的 `subagents/` 下，文件名只带子代理标识。
    let path = subagents_dir(&dir, "parent").join("agent-agent-1.ledger.json");
    assert!(path.is_file(), "the ledger file is at {path:?}");

    let read = store
        .read(&SessionId::from("parent"), &AgentId::from("agent-1"))
        .await
        .expect("the record is readable")
        .expect("the record exists");
    assert_eq!(read.status, SubagentStatus::Failed);
    assert_eq!(read.plan.agent_id, original.plan.agent_id);
    assert_eq!(read.plan.parent_session_id, original.plan.parent_session_id);
    assert_eq!(read.plan.depth, 2);
    assert_eq!(read.plan.definition_name, "reviewer");
    assert_eq!(read.plan.input.description, "review");
    // prompt 不落盘：恢复出的计划是部分计划。
    assert!(read.plan.system_prompt.is_empty());
    assert!(read.plan.input.task_prompt.is_empty());
}

#[tokio::test]
async fn a_record_round_trips_the_model_thinking_knobs_but_not_the_working_directory() {
    // 推理强度与输出上限属于模型快照，必须随台账还原；工作目录是进程级事实，不从台账还原。
    let (_dir, store) = store();
    let mut original = record("agent-2", "parent", SubagentStatus::Running, Utc::now());
    original.plan.presenter.model = Some(
        agent_runtime_contracts::execution_and_scheduling::ModelRef {
            provider: "zhipu".to_owned(),
            model: "glm5".to_owned(),
            reasoning_effort: Some("high".to_owned()),
            max_tokens: Some(64),
        },
    );
    original.plan.cwd = Some(std::path::PathBuf::from("C:/work"));
    store.write(&original).await.expect("the record is written");

    let read = store
        .read(&SessionId::from("parent"), &AgentId::from("agent-2"))
        .await
        .expect("the record is readable")
        .expect("the record exists");

    let model = read
        .plan
        .presenter
        .model
        .expect("the model snapshot is restored");
    assert_eq!(model.provider, "zhipu");
    assert_eq!(model.model, "glm5");
    assert_eq!(model.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(model.max_tokens, Some(64));
    assert!(read.plan.cwd.is_none());
}

#[tokio::test]
async fn records_are_listed_by_parent_session() {
    let (_dir, store) = store();
    store
        .write(&record(
            "a",
            "parent-a",
            SubagentStatus::Completed,
            Utc::now(),
        ))
        .await
        .unwrap();
    store
        .write(&record(
            "b",
            "parent-b",
            SubagentStatus::Completed,
            Utc::now(),
        ))
        .await
        .unwrap();
    store
        .write(&record(
            "c",
            "parent-a",
            SubagentStatus::Completed,
            Utc::now(),
        ))
        .await
        .unwrap();

    let listed = store
        .list(&SessionId::from("parent-a"))
        .await
        .expect("the list succeeds");
    let mut ids: Vec<AgentId> = listed
        .iter()
        .map(|record| record.plan.agent_id.clone())
        .collect();
    ids.sort();
    assert_eq!(ids, vec![AgentId::from("a"), AgentId::from("c")]);
}

#[tokio::test]
async fn the_same_agent_id_under_two_parent_sessions_stays_independent() {
    let (_dir, store) = store();
    let now = Utc::now();
    store
        .write(&record("agent-1", "parent-a", SubagentStatus::Failed, now))
        .await
        .unwrap();
    store
        .write(&record(
            "agent-1",
            "parent-b",
            SubagentStatus::Completed,
            now,
        ))
        .await
        .unwrap();

    // 同名标识在不同父会话下是两份互不相干的记录：读到的是各自那份。
    let from_a = store
        .read(&SessionId::from("parent-a"), &AgentId::from("agent-1"))
        .await
        .unwrap()
        .expect("parent a has its own copy");
    assert_eq!(from_a.status, SubagentStatus::Failed);
    let from_b = store
        .read(&SessionId::from("parent-b"), &AgentId::from("agent-1"))
        .await
        .unwrap()
        .expect("parent b has its own copy");
    assert_eq!(from_b.status, SubagentStatus::Completed);

    // 列表按父会话收敛：各自只看得到一条。
    for parent in ["parent-a", "parent-b"] {
        let listed = store
            .list(&SessionId::from(parent))
            .await
            .expect("the list succeeds");
        assert_eq!(listed.len(), 1, "{parent} sees exactly its own copy");
    }

    // 删除只影响指定的父会话。
    store
        .delete(&SessionId::from("parent-a"), &AgentId::from("agent-1"))
        .await
        .expect("the record is deleted");
    assert!(
        store
            .read(&SessionId::from("parent-a"), &AgentId::from("agent-1"))
            .await
            .unwrap()
            .is_none(),
        "parent a's copy is gone"
    );
    assert!(
        store
            .read(&SessionId::from("parent-b"), &AgentId::from("agent-1"))
            .await
            .unwrap()
            .is_some(),
        "parent b's copy survives"
    );
}

#[tokio::test]
async fn a_crashed_running_record_is_projected_as_interrupted() {
    let (_dir, store) = store();
    let running = record("agent-1", "parent", SubagentStatus::Running, Utc::now());
    store.write(&running).await.unwrap();

    let read = store
        .read(&SessionId::from("parent"), &AgentId::from("agent-1"))
        .await
        .unwrap()
        .expect("the record exists");
    let projected = project_restart(&read, false);
    assert_eq!(projected.status, SubagentStatus::Terminated);
    assert_eq!(projected.error_type.as_deref(), Some(PROCESS_CRASHED));
    assert!(projected.terminal_at.is_some());
    // live 记录不做投影。
    assert_eq!(project_restart(&read, true).status, SubagentStatus::Running);
}

#[tokio::test]
async fn eviction_prefers_completed_and_never_drops_a_live_record() {
    let (_dir, store) = store();
    let base = Utc::now() - ChronoDuration::seconds(100);
    for index in 0..20 {
        let status = if index == 0 {
            SubagentStatus::Failed
        } else {
            SubagentStatus::Completed
        };
        store
            .write(&record(
                &format!("agent-{index}"),
                "parent",
                status,
                base + ChronoDuration::seconds(index as i64),
            ))
            .await
            .unwrap();
    }
    // 第 21 条是一个本进程仍在跑的记录：不能被淘汰，也不计入终态上限。
    store
        .write(&record(
            "live-agent",
            "parent",
            SubagentStatus::Running,
            Utc::now(),
        ))
        .await
        .unwrap();

    let live: HashSet<AgentId> = [AgentId::from("live-agent")].into_iter().collect();
    let parent = SessionId::from("parent");
    let removed = store.prune(&parent, 20, &live).await.unwrap();
    // 终态已是 20 条，不应删除任何一条；在跑的记录更不能删除。
    assert!(removed.is_empty(), "removed: {removed:?}");
    assert!(
        store
            .read(&parent, &AgentId::from("live-agent"))
            .await
            .unwrap()
            .is_some()
    );

    // 再写一条终态：最老的 Completed 被淘汰，Failed 与在跑记录保留。
    store
        .write(&record(
            "agent-new",
            "parent",
            SubagentStatus::Completed,
            Utc::now(),
        ))
        .await
        .unwrap();
    let removed = store.prune(&parent, 20, &live).await.unwrap();
    assert_eq!(removed, vec![AgentId::from("agent-1")]);
    assert!(
        store
            .read(&parent, &AgentId::from("agent-0"))
            .await
            .unwrap()
            .is_some(),
        "a failed record is evicted after completed ones"
    );
}

#[tokio::test]
async fn eviction_only_counts_the_records_of_the_asked_parent_session() {
    let (_dir, store) = store();
    let base = Utc::now() - ChronoDuration::seconds(100);
    // 另一个父会话有 20 条终态记录（正好等于默认上限）。
    for index in 0..20 {
        store
            .write(&record(
                &format!("other-{index}"),
                "parent-b",
                SubagentStatus::Completed,
                base + ChronoDuration::seconds(index as i64),
            ))
            .await
            .unwrap();
    }
    // 被淘汰的那个父会话只有 3 条：上限按父会话计，parent-b 的 20 条不参与这次淘汰。
    for index in 0..3 {
        store
            .write(&record(
                &format!("mine-{index}"),
                "parent-a",
                SubagentStatus::Completed,
                base + ChronoDuration::seconds(index as i64),
            ))
            .await
            .unwrap();
    }

    let removed = store
        .prune(&SessionId::from("parent-a"), 2, &HashSet::new())
        .await
        .unwrap();
    assert_eq!(removed, vec![AgentId::from("mine-0")]);
    assert_eq!(
        store
            .list(&SessionId::from("parent-b"))
            .await
            .expect("the other parent still lists its records")
            .len(),
        20,
        "evicting one parent never touches another"
    );
    assert_eq!(
        store
            .list(&SessionId::from("parent-a"))
            .await
            .expect("the evicting parent keeps up to the cap")
            .len(),
        2
    );
}

#[tokio::test]
async fn a_missing_directory_reads_as_none_and_lists_as_empty() {
    let (dir, store) = store();
    let parent = SessionId::from("parent");

    // 读路径不建目录：父会话还没派发过时既没有文件、也没有副作用。
    assert!(
        store
            .read(&parent, &AgentId::from("agent-1"))
            .await
            .expect("a missing file is not an error")
            .is_none()
    );
    assert!(
        store
            .list(&parent)
            .await
            .expect("a missing directory lists nothing")
            .is_empty()
    );
    assert!(
        !subagents_dir(&dir, "parent").exists(),
        "reading never creates the subagents directory"
    );
}

#[tokio::test]
async fn a_corrupt_file_is_skipped_by_list_and_reported_by_read() {
    let (dir, store) = store();
    let parent = SessionId::from("parent");
    store
        .write(&record(
            "agent-1",
            "parent",
            SubagentStatus::Failed,
            Utc::now(),
        ))
        .await
        .unwrap();
    std::fs::write(
        subagents_dir(&dir, "parent").join(LedgerStoreLayer::file_name(&AgentId::from("broken"))),
        b"{ not a ledger",
    )
    .expect("the corrupt file is written");

    let listed = store.list(&parent).await.expect("the list skips it");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].plan.agent_id, AgentId::from("agent-1"));

    let error = store
        .read(&parent, &AgentId::from("broken"))
        .await
        .expect_err("a corrupt target is an error");
    assert_eq!(error.code(), "meta");
}
