//! 唤醒轮次真的写进任务注册表：父级用 `TaskOutput` 读到的就是本轮回复。
//!
//! 这里用**真实的**任务注册表（`codeagent-plugin-task-jobs`）与真实适配器
//! （`agent-task-jobs-adapter`），只把代理运行时与会话服务换成 `tests/support` 里的内存替身。
//! 断言落在注册表的读取入口（`TaskJobs::read`）上——也就是 `TaskOutput` 实际走的那条路径：
//!
//! 1. 同一个 `task_id`（= 子代理标识）上重开的新轮次，`task.started` 带 `is_resume`；
//! 2. 新轮次的输出文件只属于这一轮：父级读到的是本轮摘要，不是首轮那份；
//! 3. 收场后任务回到终态。
//!
//! 这三件事合起来才是“唤醒之后父级拿得到结果”。只断言任务登记发生过是不够的：登记成功但
//! 输出没有重建、或者结算没有落到任务端口，父级读到的仍然是首轮的旧内容。

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_runtime_contracts::execution_and_scheduling::AgentPresenter;
use agent_task_jobs_adapter::TaskJobsRuntime;
use codeagent_plugin_task_jobs::plugin::jobs::TaskJobsRegistry;
use core_contracts::{AgentId, CancellationToken, SessionId};
use subagent_contracts::DisabledWorkspace;
use subagent_contracts::ports::{TaskId, TaskRuntimePort};
use subagent_contracts::subagent::{CallerContext, DispatchInput, SubagentForm, SubagentStatus};
use task_jobs_contracts::{
    JobEvent, JobEventType, JobId, JobKind, JobLaunch, JobSpec, JobStatus, OutputMode, ReadOptions,
    TaskJobs, TaskJobsConfig, Terminal, Termination,
};

use codeagent_plugin_subagent::config::GateSettings;
use codeagent_plugin_subagent::subagent::dispatch::gate::DispatchGate;
use codeagent_plugin_subagent::subagent::recovery::{DeliverTracking, RecoveryLayer};
use codeagent_plugin_subagent::subagent::types::{DispatchPlan, DispatchRecord};
use codeagent_plugin_subagent::subagent::{Activations, SubagentProgress, SubagentRecovery};
use support::fake_services::{
    FakeAgentRuntime, FakeMetadataStore, FakeSession, agent_runtime_service, session_service,
};

/// 用例里的子代理标识；同时就是子会话标识与任务编号。
const AGENT: &str = "agent-1";

/// 用例里的父会话标识：任务归属与台账位置都由它决定。
const PARENT: &str = "parent";

/// 收集注册表对外事件；唤醒轮的 `task.started` 与完成通知都落在这里。
fn collector() -> (Arc<Mutex<Vec<JobEvent>>>, task_jobs_contracts::JobEvents) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let events_fn: task_jobs_contracts::JobEvents =
        Arc::new(move |event| sink.lock().unwrap().push(event));
    (events, events_fn)
}

/// 注册表配置：输出落在临时目录，配额够用。
fn config(dir: &std::path::Path) -> TaskJobsConfig {
    TaskJobsConfig {
        enabled: true,
        max_running_per_session: 4,
        output_limit: 1_048_576,
        termination_grace: Duration::from_millis(100),
        output_root: dir.to_path_buf(),
    }
}

/// 一条最小的受管任务规格；`task_id` 由调用方按用例给定。
fn spec(task_id: &str) -> JobSpec {
    JobSpec {
        kind: JobKind::Managed,
        label: "wake-up round".to_owned(),
        owner: SessionId::new(PARENT),
        parent_session_id: None,
        owning_turn: None,
        tool_call: None,
        attributes: Default::default(),
        is_resume: false,
        foreground: false,
        task_id: Some(JobId::new(task_id)),
        termination: Termination::Unsupported,
        cancel: None,
        output: OutputMode::Append,
        output_limit: None,
        liveness: Default::default(),
    }
}

/// 启动闭包：这段用例不驱动真实进程，登记即返回。
fn noop_launch() -> JobLaunch<'static> {
    Box::new(|_| Ok(()))
}

/// 一条最小可用的派发计划：标识与父会话由参数给出。
fn plan(agent_id: &str, parent_session: &str) -> DispatchPlan {
    DispatchPlan {
        agent_id: AgentId::from(agent_id),
        caller: CallerContext {
            session_id: SessionId::from(parent_session),
            agent_id: AgentId::from("lead"),
            agent_type: None,
        },
        parent_session_id: SessionId::from(parent_session),
        parent_agent_id: Some(AgentId::from("lead")),
        depth: 1,
        form: SubagentForm::Background,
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
    }
}

#[tokio::test]
async fn a_woken_round_writes_its_reply_into_the_task_output() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let (events, sink) = collector();
    let jobs = Arc::new(TaskJobsRegistry::new(config(dir.path()), sink));

    // 首轮：登记过任务、写过 READY、已经结算。父级此刻用 `TaskOutput` 读到的是这一份。
    let id = jobs
        .start(spec(AGENT), noop_launch())
        .expect("the first round registers");
    jobs.append(&id, b"READY\n")
        .expect("the first round writes its reply");
    jobs.finish(&id, Terminal::Completed, Some("READY".to_owned()));
    assert_eq!(
        jobs.get(&id).map(|view| view.status),
        Some(JobStatus::Completed)
    );

    // 唤醒：任务端口用真实适配器（真实注册表），代理运行时用替身。
    let runtime = FakeAgentRuntime::new();
    runtime.script_completed("PROTECT 8");
    let port: Arc<dyn TaskRuntimePort> = Arc::new(TaskJobsRuntime::new(jobs.clone()));
    let gate = Arc::new(DispatchGate::new(GateSettings::from_pairs(&[])));
    let parent = SessionId::from(PARENT);
    let agent_id = AgentId::from(AGENT);
    let now = chrono::Utc::now();
    gate.upsert_record(
        &parent,
        DispatchRecord {
            plan: plan(AGENT, PARENT),
            status: SubagentStatus::Completed,
            terminating: false,
            submission_id: Some("submission-1".to_owned()),
            task_id: Some(TaskId::new(AGENT)),
            summary: Some("READY".to_owned()),
            error_type: None,
            created_at: now,
            updated_at: now,
            terminal_at: Some(now),
        },
    );
    let layer = RecoveryLayer::new(
        gate,
        Arc::new(agent_runtime_service(runtime)),
        Arc::new(session_service(FakeSession::new())),
        Arc::new(FakeMetadataStore::new()),
        Some(DeliverTracking {
            activations: Arc::new(Activations::new(CancellationToken::new())),
            task_runtime: Arc::clone(&port),
            progress: Arc::new(SubagentProgress::new(Arc::clone(&port))),
            workspace: Arc::new(DisabledWorkspace),
        }),
    );

    let delivered = layer
        .deliver(&parent, &agent_id, "act on night one")
        .await
        .expect("a finished subagent accepts another round");
    assert!(!delivered.queued, "a finished record starts a new round");

    // 受理之后注册表先回到 Running（登记簿把已终态的同 id 重开为新轮次）；监控任务收场后回到 Completed。
    let mut settled = false;
    for _ in 0..400 {
        if jobs.get(&id).map(|view| view.status) == Some(JobStatus::Completed) {
            settled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(settled, "the wake-up round settles in the task registry");

    // 父级读到的就是本轮：同一编号、输出文件重建、内容是本轮摘要。
    let read = jobs
        .read(
            &id,
            ReadOptions {
                offset: 0,
                limit: 4096,
            },
        )
        .expect("the parent can read the task output");
    let text = String::from_utf8_lossy(&read.output).into_owned();
    assert!(
        text.contains("PROTECT 8"),
        "TaskOutput must show the woken round's reply, got {text:?}"
    );
    assert!(
        !text.contains("READY"),
        "the output file belongs to the new round, got {text:?}"
    );
    assert_eq!(read.status, JobStatus::Completed);

    // 两轮登记：第二轮按 `is_resume` 标记，界面与通知据此区分“重开”与“首派”。
    let events = events.lock().unwrap();
    let started: Vec<&JobEvent> = events
        .iter()
        .filter(|event| event.event_type == JobEventType::Started)
        .collect();
    assert_eq!(
        started.len(),
        2,
        "the wake-up registers exactly one new round"
    );
    assert!(
        started[0].properties.get("is_resume").is_none(),
        "the first round is not a resume"
    );
    assert_eq!(started[1].properties["is_resume"], true);
}
