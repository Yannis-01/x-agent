//! `ForkExecution`（可跟踪的继承型）的契约：真实会话分叉、父链接校验与受理后的任务登记。
//!
//! 这些用例直接驱动执行层，因此经 `src/subagent/execute_fork.rs` 的 `#[cfg(test)]` +
//! `#[path]` 入口挂进 lib 测试目标。上游四个依赖都用 `tests/support` 的内存替身：
//! `FakeSession` 记录每次 `fork_session` 的源会话与选项，并允许脚本化分叉结果（成功、错误或
//! 父链接与请求不一致）；`FakeAgentRuntime` 记录受理的提交；`FakeTaskRuntime` 记录任务登记与
//! 结算；`BackgroundLedger` 在受理后等终态并结算。
//!
//! 断言落在"替身记录了什么"与"返回值投影成什么"上，不依赖实现内部结构。

// 与其他单元测试共用同一份替身文件：多个 `#[path]` 入口会让 clippy 把同一个文件算作被加载
// 多次。这是本仓测试基座的既有形态（辅助文件只能放在 `tests/support/`），因此只在本入口放行。
#[allow(clippy::duplicate_mod)]
#[path = "../../../support/fake_services.rs"]
#[allow(dead_code)]
mod fake_services;

use std::path::PathBuf;
use std::sync::Arc;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::ports::TaskRuntimePort;
use agent_coordination_contracts::subagent::{
    CallerContext, DispatchInput, DispatchResult, IsolationMode, SubagentForm,
    SubagentMetadataStore,
};
use agent_runtime_contracts::execution_and_scheduling::AgentError;
use agent_runtime_contracts::execution_and_scheduling::AgentPresenter;
use context_management_contracts::session::{ForkMode, ForkOptions, ForkOutcome};
use core_contracts::{AgentId, CancellationToken, SessionId};
use fs_contracts::FileSystemService;

use super::*;
use crate::config::GateSettings;
use crate::subagent::MetadataStoreLayer;
use crate::subagent::gating::DispatchGate;
use crate::subagent::isolation::ISOLATION_UNAVAILABLE;
use crate::subagent::progress::SubagentProgress;
use crate::subagent::result::{ResultLayer, SubagentResults};
use crate::subagent::types::DispatchPlan;
use fake_services::{
    DiskFileStore, FakeAgentRuntime, FakeMetadataStore, FakeSession, FakeTaskRuntime,
    FakeWorkspace, agent_runtime_service, session_service,
};

/// 默认调用方的父会话标识。
const PARENT_SESSION: &str = "parent-session";
/// 默认调用方所在的会话标识。
///
/// 有意与 [`PARENT_SESSION`] 不同：生产装配里两者同值，但那会让“把 `caller.session_id`
/// 误当成父会话传给分叉”这类取值错误在测试里无法暴露。
const CALLER_SESSION: &str = "caller-session";
/// 默认调用方的代理标识。
const CALLER_AGENT: &str = "lead";
/// 默认派发计划的子代理标识。
const PLANNED_AGENT: &str = "agent-1";

/// 继承型执行的最小装配：真实服务形状 + 内存替身。
struct Rig {
    /// 被驱动的执行层。
    execution: ForkExecution,
    /// 运行时替身：记录受理的提交请求。
    runtime: FakeAgentRuntime,
    /// 会话替身：记录分叉请求，按脚本给出结果。
    session: FakeSession,
    /// 运行时服务：静默形态的替身执行层也要共用同一份。
    runtime_service:
        Arc<agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService>,
    /// 会话服务：静默形态的替身执行层也要共用同一份。
    session_service: Arc<context_management_contracts::session::service::SessionService>,
    /// 任务端口替身：记录登记与结算。
    tasks: FakeTaskRuntime,
    /// 结果层：继承型把这次运行的 submission 标识写回这里。
    results: Arc<dyn SubagentResults>,
    /// 门控台账：继承型在分叉后把记录与深度登记迁到子会话标识上，用例据此核对深度台账。
    gate: Arc<DispatchGate>,
    /// 后台监控台账：受理后由它等终态并结算。
    ledger: Arc<BackgroundLedger>,
    /// 元数据落盘的临时目录：`Drop` 时清理，用例可经 [`Rig::metadata`] 核对文件。
    metadata_directory: tempfile::TempDir,
    /// 元数据存储：继承型在建出子会话之后把这次派发的元数据落到临时目录里。
    metadata: Arc<dyn SubagentMetadataStore>,
    /// 隔离工作副本替身：请求隔离时记录建立与收尾。
    workspace: FakeWorkspace,
}

impl Rig {
    /// 用默认替身装配一条继承型执行链路（宿主没有隔离能力）。
    fn new() -> Self {
        Self::with_workspace(FakeWorkspace::disabled())
    }

    /// 用给定的隔离工作副本替身装配一条继承型执行链路。
    fn with_workspace(workspace: FakeWorkspace) -> Self {
        let runtime = FakeAgentRuntime::new();
        let metadata_directory =
            tempfile::TempDir::new().expect("a temporary directory is available");
        // 会话数据目录由替身会话回答 `{临时根}/{会话标识}`：元数据因此落在与真实宿主同形的
        // `{根}/{父会话}/subagents/` 下。
        let session = FakeSession::with_data_root(metadata_directory.path().to_path_buf());
        let tasks = FakeTaskRuntime::available();
        let runtime_service = Arc::new(agent_runtime_service(runtime.clone()));
        let session_service = Arc::new(session_service(session.clone()));
        let gate = Arc::new(DispatchGate::new(GateSettings::default()));
        let metadata: Arc<dyn SubagentMetadataStore> = Arc::new(MetadataStoreLayer::new(
            Arc::new(FileSystemService::new(DiskFileStore::new())),
            Arc::clone(&session_service),
            CancellationToken::new(),
        ));
        let results: Arc<dyn SubagentResults> =
            Arc::new(ResultLayer::new(Arc::clone(&gate), Arc::clone(&metadata)));
        let task_runtime: Arc<dyn TaskRuntimePort> = Arc::new(tasks.clone());
        let progress = Arc::new(SubagentProgress::new(Arc::clone(&task_runtime)));
        let workspace_port: Arc<dyn agent_coordination_contracts::SubagentWorkspacePort> =
            Arc::new(workspace.clone());
        let ledger = Arc::new(BackgroundLedger::new(
            CancellationToken::new(),
            Arc::clone(&task_runtime),
            Arc::clone(&progress),
            Arc::clone(&workspace_port),
        ));
        let execution = ForkExecution::tracked(
            runtime_service.clone(),
            session_service.clone(),
            task_runtime,
            Arc::clone(&results),
            Arc::clone(&ledger),
            progress,
            Arc::clone(&metadata),
            workspace_port,
        );
        Self {
            execution,
            runtime,
            session,
            runtime_service,
            session_service,
            tasks,
            results,
            gate,
            ledger,
            metadata_directory,
            metadata,
            workspace,
        }
    }

    /// 同一个分叉骨架的静默形态：不登记任务、不写元数据，只留内存记录。
    fn silent_execution(&self) -> ForkExecution {
        ForkExecution::silent(
            self.runtime_service.clone(),
            self.session_service.clone(),
            Arc::clone(&self.results),
            Arc::clone(&self.ledger),
            Arc::new(self.workspace.clone()),
        )
    }

    /// 元数据存储：与执行层共用同一份。
    fn metadata(&self) -> Arc<dyn SubagentMetadataStore> {
        Arc::clone(&self.metadata)
    }

    /// 元数据落盘的项目根目录；会话目录是它下面的 `{session_id}`。
    fn metadata_root(&self) -> &std::path::Path {
        self.metadata_directory.path()
    }
}

/// 构造一条最小可用的继承型派发计划。
fn plan() -> DispatchPlan {
    DispatchPlan {
        agent_id: AgentId::from(PLANNED_AGENT),
        caller: CallerContext {
            session_id: SessionId::from(CALLER_SESSION),
            agent_id: AgentId::from(CALLER_AGENT),
            agent_type: None,
        },
        parent_session_id: SessionId::from(PARENT_SESSION),
        parent_agent_id: Some(AgentId::from(CALLER_AGENT)),
        depth: 1,
        form: SubagentForm::InheritFork,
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
            task_prompt: "say hi".to_owned(),
            ..DispatchInput::default()
        },
    }
}

#[tokio::test]
async fn a_parent_link_mismatch_is_internal_and_registers_no_task() {
    // 分叉实现必须把新会话登记在请求的父会话下；不一致说明实现违约，不能静默接受。
    let rig = Rig::new();
    rig.session.script_fork_result(Ok(ForkOutcome {
        session_id: SessionId::from("forked-session"),
        mode: ForkMode::Clone,
        path: Some(PathBuf::from("forked-session.jsonl")),
        parent_session_id: SessionId::from("another-session"),
        copied_records: 7,
    }));

    let error = rig
        .execution
        .execute(plan())
        .await
        .expect_err("a mismatched parent link is an implementation violation");

    assert_eq!(
        error,
        AgentCoordinationError::Internal {
            detail: MISMATCHED_PARENT_DETAIL.to_owned(),
        }
    );
    // 分叉本身已经发生（不可回滚），但校验之后的步骤一步都不能做。
    assert_eq!(
        rig.session.fork_calls().len(),
        1,
        "the fork happens before the link is validated"
    );
    assert_eq!(
        rig.tasks.register_attempts(),
        0,
        "no task is registered for a session the implementation does not vouch for"
    );
    assert!(
        rig.runtime.requests().is_empty(),
        "no run is submitted on a mismatched child session"
    );
    assert!(
        rig.results
            .record(
                &SessionId::from(PARENT_SESSION),
                &AgentId::from(PLANNED_AGENT)
            )
            .await
            .is_err(),
        "the plan is never registered"
    );
}

#[tokio::test]
async fn the_fork_clones_the_parent_and_the_child_session_becomes_the_agent() {
    let rig = Rig::new();
    let plan = plan();
    // 两个会话标识有意不同：分叉源必须是 `parent_session_id`，不是调用方所在会话。
    assert_ne!(plan.caller.session_id, plan.parent_session_id);
    rig.results
        .register(plan.clone())
        .await
        .expect("the dispatch ledger accepts the plan");
    // 生产路径上派发层在铸造计划标识时同时登记深度；这里复现同一份台账形状。
    rig.gate.record_depth(&plan.agent_id, plan.depth);

    let result = rig
        .execution
        .execute(plan.clone())
        .await
        .expect("the fake session forks the parent");
    let DispatchResult::Inherited(inherited) = result else {
        panic!("an inherited dispatch returns the inherited variant");
    };

    // 结果里的代理身份就是分叉出来的子会话标识；工作区隔离不在本任务范围内。
    assert_eq!(inherited.agent_id, AgentId::from("forked-session"));
    assert_eq!(inherited.task_id.as_str(), "task-1");
    assert_eq!(inherited.workspace_path, None);
    assert_eq!(inherited.workspace_branch, None);

    // 分叉请求：clone 形态，`agent_id` 给出即子代理形态（转录落源会话目录的 `subagents/`）。
    let calls = rig.session.fork_calls();
    assert_eq!(calls.len(), 1, "the parent is forked exactly once");
    assert_eq!(calls[0].0, plan.parent_session_id);
    assert_eq!(
        calls[0].1,
        ForkOptions {
            mode: ForkMode::Clone,
            agent_id: Some(plan.agent_id.to_string()),
            at_anchor: None,
            custom_title: None,
            full: None,
            disable_persistence: false,
        }
    );

    // 任务登记与后台形态同形：归属取父会话，不是分叉出来的子会话。
    let registrations = rig.tasks.registrations();
    assert_eq!(
        registrations.len(),
        1,
        "the task is registered exactly once"
    );
    assert_eq!(registrations[0].owner_session_id, plan.parent_session_id);
    assert_eq!(
        registrations[0].parent_session_id,
        Some(plan.parent_session_id.clone())
    );

    // 运行落在分叉出来的会话上，身份取新会话标识，父代理仍是调用方。
    let requests = rig.runtime.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].session_id, SessionId::from("forked-session"));
    assert_eq!(
        requests[0].agent_options.agent_id.as_str(),
        "forked-session"
    );
    assert_eq!(
        requests[0]
            .agent_options
            .parent_agent_id
            .as_ref()
            .map(|id| id.as_str()),
        Some(CALLER_AGENT)
    );
    assert_eq!(requests[0].prompt.text, "say hi");

    // 受理之后立刻把提交标识写回台账：监控任务此后按它等待终态。
    //
    // 记录的键是**分叉出来的子会话**，不是分叉前铸造的计划标识：契约要求结果与任务投影的
    // `agent_id` 都等于子会话标识，终止/查询/恢复都按它定位。
    let child_agent = AgentId::from("forked-session");
    let record = rig
        .results
        .record(&plan.parent_session_id, &child_agent)
        .await
        .expect("the accepted submission is recorded under the forked session");
    let submission = record
        .submission_id
        .expect("the accepted submission is recorded");
    assert_eq!(record.plan.agent_id, child_agent);
    assert!(
        rig.results
            .record(&plan.parent_session_id, &plan.agent_id)
            .await
            .is_err(),
        "the planned identifier is not a session and must not keep a second record"
    );
    assert_eq!(
        rig.gate.depth_of(&child_agent),
        Some(plan.depth),
        "the depth ledger moves with the record"
    );
    assert!(
        rig.gate.depth_of(&plan.agent_id).is_none(),
        "the planned identifier leaves no depth entry behind"
    );

    rig.ledger.drain().await;
    // 等待用的是**分叉出来的子会话**，不是父会话：会话参数写错时只核对提交标识不会失败。
    let waits = rig.runtime.wait_requests();
    assert_eq!(waits.len(), 1, "the accepted run is awaited exactly once");
    assert_eq!(
        waits[0].0,
        SessionId::from("forked-session"),
        "the monitor waits on the forked child session"
    );
    assert_eq!(waits[0].1.as_str(), submission.as_str());

    // 元数据落在**父会话**目录下、以子会话标识命名：分叉出的子代理同样有一份元数据，
    // 且文件名与台账的键一致（否则进程重启后按标识找不到它）。
    let metadata = rig
        .metadata()
        .read_metadata(
            &agent_coordination_contracts::subagent::SubagentMetadataLocation {
                parent_session_id: plan.parent_session_id.clone(),
                agent_id: child_agent.clone(),
            },
        )
        .await
        .expect("the inherited metadata is readable")
        .expect("the inherited dispatch persists the metadata");
    assert_eq!(metadata.nested_agent_depth, Some(plan.depth));
    assert_eq!(metadata.description.as_deref(), Some("review"));
    assert!(
        rig.metadata_root()
            .join(plan.parent_session_id.as_str())
            .join("subagents")
            .join(format!("agent-{}.meta.json", child_agent.as_str()))
            .is_file(),
        "the metadata file is named after the forked child session"
    );
}

#[tokio::test]
async fn a_non_interactive_parent_is_refused_before_forking_a_session() {
    // headless/SDK/cron 父级没有审批应答方：继承型必须在分叉之前拒绝，不能先造子会话再发现。
    let rig = Rig::new();
    rig.runtime.script_interactive(false);

    let error = rig
        .execution
        .execute(plan())
        .await
        .expect_err("a non-interactive parent cannot inherit its context");

    assert_eq!(error, AgentCoordinationError::InheritForkNotInteractive);
    assert!(
        rig.session.fork_calls().is_empty(),
        "the session is never forked for a non-interactive parent"
    );
    assert_eq!(rig.tasks.register_attempts(), 0);
    assert!(rig.runtime.requests().is_empty());
}

#[tokio::test]
async fn an_unknown_parent_session_is_refused_before_forking_a_session() {
    // 父会话在运行时里不存在：错误必须说清是哪个会话，且同样不能先分叉。
    let rig = Rig::new();
    rig.runtime.fail_status(AgentError::NotFound);

    let error = rig
        .execution
        .execute(plan())
        .await
        .expect_err("a parent session the runtime does not know cannot inherit");

    assert_eq!(
        error,
        AgentCoordinationError::SessionNotFound {
            session_id: PARENT_SESSION.to_owned(),
        }
    );
    assert!(rig.session.fork_calls().is_empty());
}

#[tokio::test]
async fn an_unreadable_parent_status_is_internal_and_never_forks() {
    // 读不到交互式语义时按失败关闭：不猜“大概可以继承”，也不留下孤儿会话。
    let rig = Rig::new();
    rig.runtime.fail_status(AgentError::WorkerFaulted);

    let error = rig
        .execution
        .execute(plan())
        .await
        .expect_err("an unreadable parent status fails closed");

    assert_eq!(
        error,
        AgentCoordinationError::Internal {
            detail: PARENT_STATUS_UNAVAILABLE_DETAIL.to_owned(),
        }
    );
    assert!(rig.session.fork_calls().is_empty());
    assert_eq!(rig.tasks.register_attempts(), 0);
}

#[tokio::test]
async fn a_fork_failure_is_reported_without_registering_a_task() {
    // 宿主没有分叉能力（trait 缺省实现）是能力缺口，不是本次请求的入参问题。
    let rig = Rig::new();
    rig.session.script_fork_result(Err(
        context_management_contracts::session::ForkError::Unsupported,
    ));

    let error = rig
        .execution
        .execute(plan())
        .await
        .expect_err("an unsupported fork is not a success");

    assert_eq!(error, AgentCoordinationError::BackgroundUnavailable);
    assert_eq!(rig.session.fork_calls().len(), 1);
    assert_eq!(rig.tasks.register_attempts(), 0);
    assert!(rig.runtime.requests().is_empty());
}

#[tokio::test]
async fn an_unavailable_task_runtime_is_refused_before_forking_a_session() {
    // 拒绝必须先于分叉：一次注定被拒的请求不能留下孤儿会话。
    let runtime = FakeAgentRuntime::new();
    let metadata_directory = tempfile::TempDir::new().expect("a temporary directory is available");
    let session = FakeSession::with_data_root(metadata_directory.path().to_path_buf());
    let session_service = Arc::new(session_service(session.clone()));
    let tasks = FakeTaskRuntime::disabled();
    let gate = Arc::new(DispatchGate::new(GateSettings::default()));
    let results: Arc<dyn SubagentResults> = Arc::new(ResultLayer::new(
        Arc::clone(&gate),
        Arc::new(FakeMetadataStore::new()),
    ));
    let task_runtime: Arc<dyn TaskRuntimePort> = Arc::new(tasks);
    let progress = Arc::new(SubagentProgress::new(Arc::clone(&task_runtime)));
    let ledger = Arc::new(BackgroundLedger::new(
        CancellationToken::new(),
        Arc::clone(&task_runtime),
        progress.clone(),
        Arc::new(FakeWorkspace::disabled()),
    ));
    let execution = ForkExecution::tracked(
        Arc::new(agent_runtime_service(runtime)),
        Arc::clone(&session_service),
        task_runtime,
        results,
        ledger,
        progress,
        Arc::new(MetadataStoreLayer::new(
            Arc::new(FileSystemService::new(DiskFileStore::new())),
            session_service,
            CancellationToken::new(),
        )),
        Arc::new(FakeWorkspace::disabled()),
    );

    let error = execution
        .execute(plan())
        .await
        .expect_err("inheritance needs the task runtime");

    assert_eq!(error, AgentCoordinationError::BackgroundUnavailable);
    assert!(
        session.fork_calls().is_empty(),
        "the session is never forked when the task runtime is unavailable"
    );
}

#[tokio::test]
async fn isolation_creates_a_worktree_for_the_forked_child_and_returns_it() {
    // 请求隔离时：副本建在**分叉出来的子会话**上，结果里给出真实路径与分支，元数据写同一个路径。
    let rig = Rig::with_workspace(FakeWorkspace::available());
    let mut plan = plan();
    plan.isolation = Some(IsolationMode::Worktree);
    rig.results
        .register(plan.clone())
        .await
        .expect("the dispatch ledger accepts the plan");
    rig.gate.record_depth(&plan.agent_id, plan.depth);

    let result = rig
        .execution
        .execute(plan)
        .await
        .expect("the fake session forks the parent");
    let DispatchResult::Inherited(inherited) = result else {
        panic!("an inherited dispatch returns the inherited variant");
    };

    let child_session = SessionId::from("forked-session");
    assert_eq!(
        rig.workspace.creations(),
        vec![child_session.clone()],
        "the worktree is created for the forked child session, not the planned identifier"
    );
    let expected_path = std::env::temp_dir()
        .join("codeagent-isolation-worktrees")
        .join(child_session.as_str());
    assert_eq!(inherited.workspace_path, Some(expected_path.clone()));
    assert_eq!(
        inherited.workspace_branch.as_deref(),
        Some("agent/forked-session")
    );

    // 元数据里的 `worktreePath` 是同一个真实路径：父级按它去找副本。
    let metadata = rig
        .metadata()
        .read_metadata(
            &agent_coordination_contracts::subagent::SubagentMetadataLocation {
                parent_session_id: SessionId::from(PARENT_SESSION),
                agent_id: AgentId::from("forked-session"),
            },
        )
        .await
        .expect("the inherited metadata is readable")
        .expect("the inherited dispatch persists the metadata");
    assert_eq!(metadata.worktree_path, Some(expected_path));

    // 运行收场（默认脚本是完成）后由后台监控台账收尾。
    rig.ledger.drain().await;
    assert_eq!(
        rig.workspace.releases(),
        vec![child_session],
        "the worktree of the settled run is released exactly once"
    );
}

#[tokio::test]
async fn isolation_without_workspace_support_is_refused_before_forking() {
    // 宿主没有隔离能力：请求隔离的派发必须在分叉之前被拒绝，不能先造出子会话再发现。
    let rig = Rig::new();
    let mut plan = plan();
    plan.isolation = Some(IsolationMode::Worktree);

    let error = rig
        .execution
        .execute(plan)
        .await
        .expect_err("isolation needs a workspace port that is available");

    assert_eq!(
        error,
        AgentCoordinationError::Internal {
            detail: ISOLATION_UNAVAILABLE.to_owned(),
        }
    );
    assert!(
        rig.session.fork_calls().is_empty(),
        "the session is never forked without an available isolation workspace"
    );
    assert_eq!(rig.tasks.register_attempts(), 0);
    assert!(rig.runtime.requests().is_empty());
}

#[tokio::test]
async fn a_failed_isolation_creation_fails_the_dispatch_and_keeps_the_planned_key() {
    // 建立副本失败：按派发失败报出，不回退共享工作目录；分叉已经发生（不可回滚），记录迁回
    // 计划标识，交给协调器按它完成失败结算。
    let rig = Rig::with_workspace(FakeWorkspace::available());
    rig.workspace.script_create_failure();
    let mut plan = plan();
    plan.isolation = Some(IsolationMode::Worktree);
    rig.results
        .register(plan.clone())
        .await
        .expect("the dispatch ledger accepts the plan");
    rig.gate.record_depth(&plan.agent_id, plan.depth);

    let error = rig
        .execution
        .execute(plan.clone())
        .await
        .expect_err("a failed worktree creation fails the dispatch");

    assert!(matches!(error, AgentCoordinationError::Internal { .. }));
    assert_eq!(rig.session.fork_calls().len(), 1);
    assert_eq!(
        rig.tasks.register_attempts(),
        0,
        "no task is registered for a run that never started"
    );
    assert!(rig.runtime.requests().is_empty());
    assert!(
        rig.results
            .record(&plan.parent_session_id, &plan.agent_id)
            .await
            .is_ok(),
        "the record is migrated back to the planned identifier"
    );
    assert!(
        rig.results
            .record(&plan.parent_session_id, &AgentId::from("forked-session"))
            .await
            .is_err(),
        "the forked identifier does not keep a second record"
    );
}

#[tokio::test]
async fn an_isolated_silent_fork_provisions_and_releases_its_worktree() {
    // 静默 fork 的隔离口径与继承型相同：建副本、收场后收尾；差别只是不写盘、不登记任务。
    let rig = Rig::with_workspace(FakeWorkspace::available());
    let mut plan = plan();
    plan.form = SubagentForm::SilentFork;
    plan.isolation = Some(IsolationMode::Worktree);
    rig.results
        .register(plan.clone())
        .await
        .expect("the dispatch ledger accepts the plan");
    rig.gate.record_depth(&plan.agent_id, plan.depth);

    let result = rig
        .silent_execution()
        .execute(plan)
        .await
        .expect("the fake session forks the parent");
    assert!(matches!(result, DispatchResult::SilentFork(_)));

    let child_session = SessionId::from("forked-session");
    assert_eq!(rig.workspace.creations(), vec![child_session.clone()]);
    assert_eq!(
        rig.tasks.register_attempts(),
        0,
        "a silent fork registers no task"
    );

    rig.ledger.drain().await;
    assert_eq!(
        rig.workspace.releases(),
        vec![child_session],
        "the silent fork releases its worktree once the run settles"
    );
}

#[tokio::test]
async fn a_silent_fork_asks_for_a_non_persistent_child_session() {
    // 静默 fork 不写会话文件：分叉请求必须带 `disable_persistence`；继承型的要求由上面用例的
    // `ForkOptions` 全等断言覆盖（值为 `false`）。
    let rig = Rig::new();
    let mut plan = plan();
    plan.form = SubagentForm::SilentFork;
    rig.results
        .register(plan.clone())
        .await
        .expect("the dispatch ledger accepts the plan");
    rig.gate.record_depth(&plan.agent_id, plan.depth);

    rig.silent_execution()
        .execute(plan)
        .await
        .expect("the fake session forks the parent");

    let calls = rig.session.fork_calls();
    assert_eq!(calls.len(), 1, "the parent is forked exactly once");
    assert!(
        calls[0].1.disable_persistence,
        "a silent fork keeps its child session in memory"
    );
}
