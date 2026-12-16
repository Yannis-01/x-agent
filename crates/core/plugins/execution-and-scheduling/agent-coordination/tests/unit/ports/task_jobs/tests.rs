//! `task-jobs` 适配器：逐字段映射、登记回执的输出位置、错误矩阵与结算/终止来源。
//!
//! 用例直接驱动适配器（它不是公开业务类型），因此通过 `src/ports/task_jobs.rs` 里的
//! `#[cfg(test)]` + `#[path]` 入口挂进 lib 测试目标。登记簿是脚本化替身
//! （[`fake_task_jobs`]）：它记录每次调用的完整入参、按方法各自排队的结果回答，所以每个映射
//! 分支都能单独钉住，错误矩阵也不会在用例之间串扰。
//!
//! 这些用例钉住的是**翻译**，不是注册表语义：登记簿自己的行为（准入、配额、清理）由
//! `task-jobs` 插件的测试覆盖。这里关心的是端口字段一个都不丢、结果分支一个都不错。

use super::*;

use std::path::PathBuf;
use std::sync::Arc;

use agent_coordination_contracts::ports::{
    CancelHook, CancelOrigin, OutputRef, TaskError, TaskHandle, TaskId, TaskKind, TaskProgress,
    TaskStatus, TaskTerminalResult, TaskTerminalStatus, ToolCallRef,
};
use core_contracts::SessionId;
use task_jobs_contracts::{
    JobId, JobKind, JobStatus, JobsError, Liveness, OutputMode, StopCause, StopResult, Terminal,
    Termination,
};

use self::fake_task_jobs::{FakeTaskJobs, TaskJobsCall};

#[path = "../../../support/fake_task_jobs.rs"]
mod fake_task_jobs;

/// 端口侧的登记上下文：归属字段取不同取值，映射接错字段就会在断言里现形。
///
/// `root_session_id`、`owner_session_id`、`parent_session_id` 三者互不相同：把 `owner` 与
/// `parent` 混用实现（例如 `parent_session_id: Some(owner.clone())`）会在这里失败。
fn registration() -> TaskRegistration {
    TaskRegistration {
        kind: TaskKind::LocalAgent,
        description: "review".to_owned(),
        // 子代理标识（= 子会话标识）：映射接地后登记簿里的任务编号就是它。
        task_id: Some(TaskId::from("agent-1")),
        root_session_id: SessionId::from("root-session"),
        owner_session_id: SessionId::from("leader-session"),
        parent_session_id: Some(SessionId::from("parent-session")),
        tool_call: Some(ToolCallRef {
            tool_use_id: "call-1".to_owned(),
            task_type: Some("subagent".to_owned()),
            turn_id: Some(core_contracts::TurnId::from("turn-1")),
            attributes: {
                let mut attributes = serde_json::Map::new();
                attributes.insert("agent_type".into(), serde_json::json!("reviewer"));
                attributes
            },
        }),
        attributes: registration_attributes(),
        counts_as_subagent: true,
        foreground: true,
    }
}

/// 端口侧的登记属性：两条属性一起证明适配器整体搬运，而不是只认 `agent_type` 一个键。
fn registration_attributes() -> serde_json::Map<String, serde_json::Value> {
    let mut attributes = serde_json::Map::new();
    attributes.insert("agent_type".into(), serde_json::json!("reviewer"));
    attributes.insert("origin".into(), serde_json::json!("dispatch"));
    attributes
}

/// 《registration》里的工具调用在登记簿一侧的期望形状。
fn registry_tool_call() -> task_jobs_contracts::ToolCallRef {
    task_jobs_contracts::ToolCallRef {
        tool_use_id: "call-1".to_owned(),
        task_type: Some("subagent".to_owned()),
        turn_id: Some(core_contracts::TurnId::from("turn-1")),
        attributes: {
            let mut attributes = serde_json::Map::new();
            attributes.insert("agent_type".into(), serde_json::json!("reviewer"));
            attributes
        },
    }
}

#[test]
fn the_adapter_reports_itself_available() {
    // 适配器只在服务槽有值时被构造，因此“被构造”本身就是可用信号。
    let runtime = TaskJobsRuntime::new(Arc::new(FakeTaskJobs::new()));
    assert!(
        runtime.is_available(),
        "a resolved registry means the runtime is available"
    );
}

#[test]
fn the_registration_maps_every_job_spec_field() {
    let spec = job_spec(registration(), None);

    assert_eq!(
        spec.kind,
        JobKind::Managed,
        "a coordinated task is producer driven, never a registry process"
    );
    assert_eq!(spec.label, "review", "the description is the display label");
    assert_eq!(
        spec.owner,
        SessionId::from("leader-session"),
        "the registry owner is the owner (parent/leader) session, not the child"
    );
    assert_eq!(
        spec.parent_session_id,
        Some(SessionId::from("parent-session")),
        "the direct parent session is passed through unchanged"
    );
    assert_eq!(
        spec.owning_turn,
        Some(core_contracts::TurnId::from("turn-1")),
        "the turn rides along with the tool call; the port has no separate field"
    );
    assert_eq!(
        spec.tool_call.as_ref(),
        Some(&registry_tool_call()),
        "every tool call field is translated, none dropped"
    );
    assert_eq!(
        spec.termination,
        Termination::Unsupported,
        "the registry cannot stop a coordinated task, and no closure pretends otherwise"
    );
    assert!(
        spec.cancel.is_none(),
        "an unsupported termination carries no cancellation closure"
    );
    assert_eq!(
        spec.output,
        OutputMode::None,
        "a foreground registration has no output file: the result is delivered synchronously"
    );
    assert!(
        spec.output_limit.is_none(),
        "the registry default output limit applies"
    );
    assert_eq!(
        spec.liveness,
        Liveness::ActivityObserved,
        "a running subagent is judged by observed activity"
    );
    assert_eq!(
        spec.attributes,
        registration_attributes(),
        "producer attributes are forwarded as-is, so `task.*` events can carry the subagent type"
    );
    assert!(
        !spec.is_resume,
        "a cooperative registration is never a resume of a terminal task"
    );
    assert!(
        spec.foreground,
        "the foreground flag is a producer declaration and must survive the mapping"
    );
    assert_eq!(
        spec.task_id,
        Some(JobId::new("agent-1")),
        "the producer-specified id is the subagent id, only its type changes"
    );
}

#[test]
fn a_cancel_hook_registers_a_stoppable_task_and_maps_the_cause() {
    // 取消融合：有钩子才有 `CancelClosure`，通用任务取消接口因此可用；登记簿把停止原因交给
    // 钩子时，要能翻回端口的终止来源。
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&recorded);
    let hook: CancelHook = Arc::new(move |origin| sink.lock().unwrap().push(origin));

    let spec = job_spec(registration(), Some(hook));
    assert_eq!(
        spec.termination,
        Termination::CancelClosure,
        "a task with a cancel hook is stoppable through the generic task API"
    );
    let cancel = spec
        .cancel
        .as_ref()
        .expect("the cancel closure is registered with the spec");
    cancel(StopCause::User);
    cancel(StopCause::System);
    assert_eq!(
        *recorded.lock().unwrap(),
        vec![CancelOrigin::User, CancelOrigin::Shutdown],
        "the registry cause is mapped back to the port origin"
    );
}

#[test]
fn a_registration_without_a_cancel_hook_stays_unsupported() {
    let spec = job_spec(registration(), None);
    assert_eq!(
        spec.termination,
        Termination::Unsupported,
        "a task without a cancel hook cannot be stopped through the generic task API"
    );
    assert!(
        spec.cancel.is_none(),
        "an unsupported termination carries no cancellation closure"
    );
}

#[test]
fn a_registration_returns_the_output_path_from_the_launch_context() {
    let fake = FakeTaskJobs::new();
    fake.script_output_path(Some(PathBuf::from("out.log")));
    let runtime = TaskJobsRuntime::new(Arc::new(fake.clone()));

    let receipt = runtime
        .register(registration(), None)
        .expect("the registry accepts the registration");

    assert_eq!(
        receipt.handle.task_id.as_str(),
        "task-1",
        "the registry id is carried back unchanged"
    );
    assert_eq!(
        receipt.output,
        Some(OutputRef {
            path: PathBuf::from("out.log"),
        }),
        "the receipt carries the output path the launch context gave"
    );
    assert_eq!(
        fake.started_specs().len(),
        1,
        "exactly one registration reached the registry"
    );
}

#[test]
fn a_registration_without_an_output_file_has_no_output_reference() {
    let fake = FakeTaskJobs::new();
    fake.script_output_path(None);
    let runtime = TaskJobsRuntime::new(Arc::new(fake.clone()));

    let receipt = runtime
        .register(registration(), None)
        .expect("the registry accepts the registration");

    assert!(
        receipt.output.is_none(),
        "a launch context without an output path yields no output reference"
    );
}

#[test]
fn every_registry_error_maps_to_a_port_error() {
    let fake = FakeTaskJobs::new();
    let runtime = TaskJobsRuntime::new(Arc::new(fake.clone()));

    fake.script_start_error(JobsError::QuotaExceeded);
    assert_eq!(
        runtime.register(registration(), None).unwrap_err(),
        TaskError::QuotaExhausted,
        "a full session quota is reported as an exhausted quota"
    );

    fake.script_start_error(JobsError::NotFound(JobId::new("task-9")));
    assert_eq!(
        runtime.register(registration(), None).unwrap_err(),
        TaskError::NotFound {
            task_id: "task-9".to_owned(),
        },
        "a missing registry entry keeps the requested task id"
    );

    fake.script_start_error(JobsError::InvalidSpec);
    assert!(
        matches!(
            runtime.register(registration(), None).unwrap_err(),
            TaskError::InvalidInput { .. }
        ),
        "a rejected spec is a caller error"
    );

    fake.script_start_error(JobsError::Unavailable);
    assert_eq!(
        runtime.register(registration(), None).unwrap_err(),
        TaskError::Unavailable,
        "an unavailable registry stays unavailable"
    );

    // 其余取值（没有更好落点的失败）一律按“不可用”回答，不发明新语义。
    fake.script_start_error(JobsError::OutputUnavailable);
    assert_eq!(
        runtime.register(registration(), None).unwrap_err(),
        TaskError::Unavailable,
        "an unavailable output file has no dedicated port error"
    );
    fake.script_start_error(JobsError::UnsupportedType(JobId::new("task-9")));
    assert_eq!(
        runtime.register(registration(), None).unwrap_err(),
        TaskError::Unavailable,
        "an unsupported task type has no dedicated port error"
    );

    assert_eq!(
        fake.start_attempts(),
        6,
        "each scripted failure is one registration attempt"
    );
    assert!(
        fake.started_specs().is_empty(),
        "a rejected registration commits nothing"
    );
}

#[test]
fn progress_reports_only_the_last_tool_and_does_not_move_the_task() {
    let fake = FakeTaskJobs::new();
    let runtime = TaskJobsRuntime::new(Arc::new(fake.clone()));
    let handle = TaskHandle {
        task_id: TaskId::new("task-1"),
    };

    let status = runtime
        .progress(
            &handle,
            TaskProgress {
                round: 3,
                last_tool: Some("Read".to_owned()),
            },
        )
        .expect("progress is accepted");

    assert_eq!(
        status,
        TaskStatus::Running,
        "progress never moves a task to a terminal state"
    );
    let reports = fake.progress_reports();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].0, JobId::new("task-1"));
    assert_eq!(reports[0].1.last_tool_name.as_deref(), Some("Read"));
    assert!(
        reports[0].1.description.is_none(),
        "the port carries no progress description"
    );
    assert!(
        reports[0].1.usage.is_none(),
        "the port carries no usage at progress time"
    );
    assert!(
        reports[0].1.summary.is_none(),
        "a progress report is not a settlement summary"
    );
}

#[test]
fn finishing_appends_the_summary_before_settling() {
    let fake = FakeTaskJobs::new();
    let runtime = TaskJobsRuntime::new(Arc::new(fake.clone()));
    let handle = TaskHandle {
        task_id: TaskId::new("task-1"),
    };

    let status = runtime
        .finish(
            &handle,
            TaskTerminalResult {
                status: TaskTerminalStatus::Completed,
                summary: Some("done".to_owned()),
                usage: None,
            },
        )
        .expect("the settlement is accepted");

    assert_eq!(status, TaskStatus::Completed);
    assert_eq!(
        fake.appends(),
        vec![(JobId::new("task-1"), b"done\n".to_vec())],
        "the summary reaches the task output as one line before the settlement"
    );
    assert_eq!(
        fake.finishes(),
        vec![(
            JobId::new("task-1"),
            Terminal::Completed,
            Some("done".to_owned()),
        )],
        "the completion is settled with the same summary"
    );
    assert_eq!(
        fake.calls(),
        vec![
            TaskJobsCall::Append(JobId::new("task-1")),
            TaskJobsCall::Finish(JobId::new("task-1"), Terminal::Completed),
        ],
        "the summary is written to the output before the task is settled"
    );
}

#[test]
fn a_failed_settlement_maps_to_the_failed_terminal() {
    let fake = FakeTaskJobs::new();
    let runtime = TaskJobsRuntime::new(Arc::new(fake.clone()));
    let handle = TaskHandle {
        task_id: TaskId::new("task-1"),
    };

    let status = runtime
        .finish(
            &handle,
            TaskTerminalResult {
                status: TaskTerminalStatus::Failed,
                summary: Some("it broke".to_owned()),
                usage: None,
            },
        )
        .expect("the settlement is accepted");

    assert_eq!(status, TaskStatus::Failed);
    assert_eq!(
        fake.finishes(),
        vec![(
            JobId::new("task-1"),
            Terminal::Failed,
            Some("it broke".to_owned()),
        )]
    );
}

#[test]
fn a_settlement_without_a_summary_appends_nothing() {
    let fake = FakeTaskJobs::new();
    let runtime = TaskJobsRuntime::new(Arc::new(fake.clone()));
    let handle = TaskHandle {
        task_id: TaskId::new("task-1"),
    };

    runtime
        .finish(
            &handle,
            TaskTerminalResult {
                status: TaskTerminalStatus::Completed,
                summary: None,
                usage: None,
            },
        )
        .expect("the settlement is accepted");

    assert!(fake.appends().is_empty(), "no summary means no output line");
    assert_eq!(
        fake.finishes(),
        vec![(JobId::new("task-1"), Terminal::Completed, None)],
        "the task is still settled"
    );
}

#[test]
fn a_failed_summary_append_still_settles_the_task() {
    let fake = FakeTaskJobs::new();
    fake.script_append_error(JobsError::OutputUnavailable);
    let runtime = TaskJobsRuntime::new(Arc::new(fake.clone()));
    let handle = TaskHandle {
        task_id: TaskId::new("task-1"),
    };

    let status = runtime
        .finish(
            &handle,
            TaskTerminalResult {
                status: TaskTerminalStatus::Completed,
                summary: Some("done".to_owned()),
                usage: None,
            },
        )
        .expect("a missing output file does not block the settlement");

    assert_eq!(status, TaskStatus::Completed);
    assert_eq!(
        fake.finishes().len(),
        1,
        "the task must not be left running because the summary could not be written"
    );
    assert_eq!(
        fake.calls(),
        vec![TaskJobsCall::Finish(
            JobId::new("task-1"),
            Terminal::Completed
        )],
        "a rejected append is skipped and the settlement still happens exactly once"
    );
}

#[test]
fn stop_maps_each_origin_to_the_registry_cause() {
    // 登记簿只区分“用户/外部”与“系统级联”：父级和用户是同一种，关闭与重启补记是同一种。
    let fake = FakeTaskJobs::new();
    let runtime = TaskJobsRuntime::new(Arc::new(fake.clone()));
    let task_id = TaskId::new("task-1");

    for (index, (origin, expected)) in [
        (CancelOrigin::Parent, StopCause::User),
        (CancelOrigin::User, StopCause::User),
        (CancelOrigin::Shutdown, StopCause::System),
        (CancelOrigin::Crash, StopCause::System),
    ]
    .into_iter()
    .enumerate()
    {
        let status = runtime
            .stop(&task_id, origin)
            .expect("the stop request is accepted");
        assert_eq!(status, TaskStatus::Stopped, "a requested stop is stopped");
        let calls = fake.stop_calls();
        assert_eq!(
            calls.len(),
            index + 1,
            "each port call reaches the registry exactly once"
        );
        assert_eq!(
            calls.last().map(|(_, cause)| *cause),
            Some(expected),
            "the origin maps to the registry cause"
        );
    }
}

#[test]
fn stop_projects_every_registry_result() {
    let fake = FakeTaskJobs::new();
    let runtime = TaskJobsRuntime::new(Arc::new(fake.clone()));
    let task_id = TaskId::new("task-1");

    fake.script_stop(Ok(StopResult::AlreadyTerminal(JobStatus::Completed)));
    assert_eq!(
        runtime.stop(&task_id, CancelOrigin::Parent).unwrap(),
        TaskStatus::Completed,
        "an already completed task keeps its terminal status"
    );

    fake.script_stop(Ok(StopResult::AlreadyTerminal(JobStatus::Failed)));
    assert_eq!(
        runtime.stop(&task_id, CancelOrigin::Parent).unwrap(),
        TaskStatus::Failed,
        "an already failed task keeps its terminal status"
    );

    fake.script_stop(Ok(StopResult::AlreadyTerminal(JobStatus::Terminated)));
    assert_eq!(
        runtime.stop(&task_id, CancelOrigin::Parent).unwrap(),
        TaskStatus::Stopped
    );

    fake.script_stop(Ok(StopResult::AlreadyStopping));
    assert_eq!(
        runtime.stop(&task_id, CancelOrigin::Parent).unwrap(),
        TaskStatus::Running,
        "a stop already in flight is not reported as stopped yet"
    );

    fake.script_stop(Err(JobsError::NotFound(JobId::new("task-1"))));
    assert_eq!(
        runtime.stop(&task_id, CancelOrigin::Parent).unwrap_err(),
        TaskError::NotFound {
            task_id: "task-1".to_owned(),
        }
    );
}

#[test]
fn a_registry_refusal_to_stop_settles_the_coordinated_task_instead_of_leaving_it_running() {
    // 协调任务登记为不可停止：登记簿对 stop 返回 UnsupportedType。协调链路在调用之前已经中断
    // Run，适配器必须把任务写成终态（失败 + “terminated by caller”），不能让它停在 Running。
    let fake = FakeTaskJobs::new();
    let runtime = TaskJobsRuntime::new(Arc::new(fake.clone()));
    let task_id = TaskId::new("task-1");

    fake.script_stop(Err(JobsError::UnsupportedType(JobId::new("task-1"))));
    let status = runtime
        .stop(&task_id, CancelOrigin::Parent)
        .expect("the coordination path still settles the task");

    assert_eq!(
        status,
        TaskStatus::Failed,
        "the registry cannot express a caller termination for this task type"
    );
    assert_eq!(
        fake.finishes(),
        vec![(
            JobId::new("task-1"),
            Terminal::Failed,
            Some("terminated by caller".to_owned()),
        )],
        "the task is settled as failed instead of staying Running"
    );
}

#[test]
fn every_registry_status_projects_to_a_port_status() {
    assert_eq!(task_status(JobStatus::Foreground), TaskStatus::Running);
    assert_eq!(task_status(JobStatus::Running), TaskStatus::Running);
    assert_eq!(
        task_status(JobStatus::Stopping),
        TaskStatus::Running,
        "the registry's stopping state is not exposed as a separate port status"
    );
    assert_eq!(task_status(JobStatus::Completed), TaskStatus::Completed);
    assert_eq!(task_status(JobStatus::Failed), TaskStatus::Failed);
    assert_eq!(task_status(JobStatus::Terminated), TaskStatus::Stopped);
}
