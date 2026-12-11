//! 跨重启台账存储层的单元测试：文件布局、往返、投影、淘汰与损坏文件。

#[path = "../../../support/fake_services.rs"]
#[allow(dead_code)]
mod fake_services;

use std::collections::HashSet;

use agent_coordination_contracts::subagent::{CallerContext, DispatchInput, SubagentForm};
use chrono::{Duration as ChronoDuration, Utc};
use fs_contracts::FileSystemService;
use tempfile::TempDir;

use super::*;
use crate::subagent::types::{DispatchPlan, DispatchRecord};
use fake_services::DiskFileStore;

/// 构造一个使用临时目录的存储层；返回目录句柄，调用方须让它存活到用例结束。
fn store() -> (TempDir, Arc<LedgerStoreLayer>) {
    let dir = TempDir::new().expect("a temporary directory");
    let layer = Arc::new(LedgerStoreLayer::new(
        Arc::new(FileSystemService::new(DiskFileStore::new())),
        dir.path().join(LEDGER_DIR),
        core_contracts::CancellationToken::new(),
    ));
    (dir, layer)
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
            definition_name: "reviewer".to_owned(),
            system_prompt: "You review changes.".to_owned(),
            tool_policy: None,
            model: None,
            permission_mode: None,
            isolation: None,
            max_turns: None,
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
    let (_dir, store) = store();
    let original = record("agent-1", "parent", SubagentStatus::Failed, Utc::now());
    store.write(&original).await.expect("the record is written");

    let read = store
        .read_any(&AgentId::from("agent-1"))
        .await
        .expect("the record is readable")
        .expect("the record exists");
    assert_eq!(read.status, SubagentStatus::Failed);
    assert_eq!(read.plan.agent_id, original.plan.agent_id);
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
    original.plan.model = Some(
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
        .read_any(&AgentId::from("agent-2"))
        .await
        .expect("the record is readable")
        .expect("the record exists");

    let model = read.plan.model.expect("the model snapshot is restored");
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

    let listed = store
        .list(&SessionId::from("parent-a"))
        .await
        .expect("the list succeeds");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].plan.agent_id, AgentId::from("a"));
}

#[tokio::test]
async fn a_crashed_running_record_is_projected_as_interrupted() {
    let (_dir, store) = store();
    let running = record("agent-1", "parent", SubagentStatus::Running, Utc::now());
    store.write(&running).await.unwrap();

    let read = store
        .read_any(&AgentId::from("agent-1"))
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
    let removed = store
        .prune(&SessionId::from("parent"), 20, &live)
        .await
        .unwrap();
    // 终态已是 20 条，不应删除任何一条；在跑的记录更不能删除。
    assert!(removed.is_empty(), "removed: {removed:?}");
    assert!(
        store
            .read_any(&AgentId::from("live-agent"))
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
    let removed = store
        .prune(&SessionId::from("parent"), 20, &live)
        .await
        .unwrap();
    assert_eq!(removed, vec![AgentId::from("agent-1")]);
    assert!(
        store
            .read_any(&AgentId::from("agent-0"))
            .await
            .unwrap()
            .is_some(),
        "a failed record is evicted after completed ones"
    );
}

#[tokio::test]
async fn a_corrupt_file_is_skipped_by_list_and_reported_by_read() {
    let (_dir, store) = store();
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
        store.root.join(LedgerStoreLayer::file_name(
            &AgentId::from("broken"),
            &SessionId::from("parent"),
        )),
        b"{ not a ledger",
    )
    .expect("the corrupt file is written");

    let listed = store
        .list(&SessionId::from("parent"))
        .await
        .expect("the list skips the corrupt file");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].plan.agent_id, AgentId::from("agent-1"));

    let error = store
        .read_any(&AgentId::from("broken"))
        .await
        .expect_err("a corrupt target is an error");
    assert_eq!(error.code(), "meta");
}
