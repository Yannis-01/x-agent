//! 任务注册表的行为：登记、输出、停止、配额、会话清理与崩溃恢复。

use codeagent_plugin_task_jobs::plugin::jobs::TaskJobsRegistry;
use core_contracts::SessionId;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use task_jobs_contracts::{
    JobEvent, JobEventType, JobId, JobKind, JobLaunch, JobSpec, JobStatus, JobsError, OutputMode,
    ProcessRegistration, RecoveryErrorType, StopCause, StopResult, TaskJobs, Terminal, Termination,
};

const TRUNCATION_NOTICE: &[u8] = b"\n[output truncated: the task output limit was reached]\n";

fn collector() -> (Arc<Mutex<Vec<JobEvent>>>, task_jobs_contracts::JobEvents) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let events_fn: task_jobs_contracts::JobEvents =
        Arc::new(move |event| sink.lock().unwrap().push(event));
    (events, events_fn)
}

fn config(dir: &std::path::Path) -> task_jobs_contracts::TaskJobsConfig {
    task_jobs_contracts::TaskJobsConfig {
        max_running_per_session: 2,
        output_limit: 1024,
        termination_grace: std::time::Duration::from_millis(100),
        output_root: dir.to_path_buf(),
        archive_root: dir.join("archive"),
        recovery_grace_period: std::time::Duration::from_secs(24 * 60 * 60),
    }
}

fn spec(owner: &str, termination: Termination) -> JobSpec {
    JobSpec {
        kind: JobKind::Managed,
        label: "test job".to_owned(),
        owner: SessionId::new(owner),
        parent_session_id: None,
        owning_turn: None,
        tool_call: None,
        termination,
        cancel: None,
        output: OutputMode::Append,
        output_limit: None,
        liveness: Default::default(),
        counts_as_subagent: false,
    }
}

fn noop_launch() -> JobLaunch<'static> {
    Box::new(|_| Ok(()))
}

/// 可控的假进程：终止被调用时记录标记，并让等待方立即返回。
struct FakeProcess {
    terminated: Arc<AtomicBool>,
    exited: Arc<tokio::sync::Notify>,
}

impl FakeProcess {
    fn new() -> (Arc<Self>, Arc<AtomicBool>) {
        let terminated = Arc::new(AtomicBool::new(false));
        (
            Arc::new(Self {
                terminated: Arc::clone(&terminated),
                exited: Arc::new(tokio::sync::Notify::new()),
            }),
            terminated,
        )
    }
}

impl task_jobs_contracts::ProcessRange for FakeProcess {
    fn wait(&self) -> futures_util::future::BoxFuture<'_, std::io::Result<Option<i32>>> {
        Box::pin(async {
            self.exited.notified().await;
            Ok(Some(0))
        })
    }
    fn terminate(&self) -> futures_util::future::BoxFuture<'_, std::io::Result<()>> {
        self.terminated.store(true, Ordering::Release);
        self.exited.notify_waiters();
        Box::pin(async { Ok(()) })
    }
}
#[tokio::test]
async fn handle_registered_after_start_returns_is_still_supervised() {
    // 生产方的启动是异步的：launch 闭包返回时还没有句柄，句柄在之后到达。
    // 注册表必须在这时补上监督，否则进程退出后记录永远不会结算。
    let dir = tempfile::tempdir().unwrap();
    let (_events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let registration = Arc::new(Mutex::new(None::<ProcessRegistration>));
    let id = registry
        .start(
            spec("session-1", Termination::ProcessTree),
            Box::new({
                let registration = registration.clone();
                move |launch: task_jobs_contracts::LaunchContext| {
                    *registration.lock().unwrap() = Some(launch.process.clone());
                    Ok(())
                }
            }),
        )
        .unwrap();
    let (process, terminated) = FakeProcess::new();
    let handle: task_jobs_contracts::ProcessHandle = process.clone();
    registration
        .lock()
        .unwrap()
        .as_ref()
        .expect("launch captured the registration")
        .register(handle);
    assert_eq!(
        registry.get(&id).unwrap().status,
        JobStatus::Running,
        "a registered handle alone does not settle the record"
    );
    terminated.store(true, Ordering::Release);
    // notify_one stores a permit, so the supervisor observes the exit even if
    // it has not reached `notified().await` yet.
    process.exited.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while registry.get(&id).unwrap().status != JobStatus::Completed {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the late-registered handle is supervised and settles");
}

#[tokio::test]
async fn start_registers_running_job_and_emits_started() {
    let dir = tempfile::tempdir().unwrap();
    let (events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let id = registry
        .start(spec("session-1", Termination::Unsupported), noop_launch())
        .unwrap();
    let jobs = registry.list(&SessionId::new("session-1"));
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].status, JobStatus::Running);
    assert_eq!(jobs[0].id, id);
    assert!(
        jobs[0]
            .output_file
            .as_ref()
            .is_some_and(|path| path.is_file())
    );
    let events = events.lock().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_type, JobEventType::Started);
    assert_eq!(events[0].task_id, id);
}

#[tokio::test]
async fn finish_settles_and_emits_notification_once() {
    let dir = tempfile::tempdir().unwrap();
    let (events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let id = registry
        .start(spec("session-1", Termination::Unsupported), noop_launch())
        .unwrap();
    registry.finish(&id, Terminal::Completed, Some("done".to_owned()));
    registry.finish(&id, Terminal::Failed, Some("late".to_owned()));
    assert_eq!(registry.get(&id).unwrap().status, JobStatus::Completed);
    assert_eq!(registry.get(&id).unwrap().summary.as_deref(), Some("done"));
    let events = events.lock().unwrap();
    let notifications: Vec<_> = events
        .iter()
        .filter(|event| event.event_type == JobEventType::Notification)
        .collect();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].properties["status"], "completed");
    assert_eq!(notifications[0].properties["summary"], "done");
}

#[tokio::test]
async fn quota_rejects_beyond_limit_without_side_effects() {
    let dir = tempfile::tempdir().unwrap();
    let (_events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let first = registry
        .start(spec("session-1", Termination::Unsupported), noop_launch())
        .unwrap();
    registry
        .start(spec("session-1", Termination::Unsupported), noop_launch())
        .unwrap();
    let error = registry
        .start(spec("session-1", Termination::Unsupported), noop_launch())
        .unwrap_err();
    assert!(matches!(error, JobsError::QuotaExceeded));
    assert_eq!(registry.list(&SessionId::new("session-1")).len(), 2);
    registry.finish(&first, Terminal::Completed, None);
    registry
        .start(spec("session-1", Termination::Unsupported), noop_launch())
        .unwrap();
    assert_eq!(registry.list(&SessionId::new("session-1")).len(), 3);
}

#[tokio::test]
async fn append_writes_output_and_enforces_limit() {
    let dir = tempfile::tempdir().unwrap();
    let (_events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let id = registry
        .start(spec("session-1", Termination::Unsupported), noop_launch())
        .unwrap();
    let written = registry.append(&id, b"hello").unwrap();
    assert_eq!(written, 5);
    let result = registry
        .read(
            &id,
            task_jobs_contracts::ReadOptions {
                offset: 0,
                limit: 1024,
            },
        )
        .unwrap();
    assert_eq!(result.output, b"hello");
    registry.append(&id, &vec![b'x'; 2048]).unwrap();
    let view = registry.get(&id).unwrap();
    assert!(view.truncated);
    let result = registry
        .read(
            &id,
            task_jobs_contracts::ReadOptions {
                offset: 0,
                limit: 4096,
            },
        )
        .unwrap();
    assert!(
        result
            .output
            .windows(TRUNCATION_NOTICE.len())
            .any(|window| window == TRUNCATION_NOTICE)
    );
}

#[tokio::test]
async fn cancel_closure_stops_and_marks_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let (events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let cancelled = Arc::new(Mutex::new(false));
    let flag = cancelled.clone();
    let mut job = spec("session-1", Termination::CancelClosure);
    job.cancel = Some(Arc::new(move |cause| {
        assert_eq!(cause, StopCause::User);
        *flag.lock().unwrap() = true;
    }));
    let id = registry.start(job, noop_launch()).unwrap();
    let result = registry.stop(&id, StopCause::User).unwrap();
    assert_eq!(result, StopResult::Requested);
    assert!(*cancelled.lock().unwrap());
    assert_eq!(registry.get(&id).unwrap().status, JobStatus::Terminated);
    let events = events.lock().unwrap();
    let notification = events
        .iter()
        .find(|event| event.event_type == JobEventType::Notification)
        .unwrap();
    assert_eq!(notification.properties["status"], "stopped");
    assert_eq!(notification.properties["cancelled"], true);
    let again = registry.stop(&id, StopCause::User).unwrap();
    assert!(matches!(again, StopResult::AlreadyTerminal(_)));
}

#[tokio::test]
async fn start_is_rejected_after_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let (_events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    registry.shutdown();
    let error = registry
        .start(spec("session-1", Termination::Unsupported), noop_launch())
        .unwrap_err();
    assert!(matches!(error, JobsError::Unavailable));
    assert!(registry.list(&SessionId::new("session-1")).is_empty());
    assert!(
        registry
            .list_recovery_candidates(&SessionId::new("session-1"))
            .is_empty()
    );
}

#[tokio::test]
async fn failed_launch_withdraws_the_record_and_the_archive() {
    let dir = tempfile::tempdir().unwrap();
    let (_events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let error = registry
        .start(
            spec("session-1", Termination::Unsupported),
            Box::new(|_| Err(JobsError::OutputUnavailable)),
        )
        .unwrap_err();
    assert!(matches!(error, JobsError::OutputUnavailable));
    assert!(registry.list(&SessionId::new("session-1")).is_empty());
    assert!(
        registry
            .list_recovery_candidates(&SessionId::new("session-1"))
            .is_empty()
    );
}

#[tokio::test]
async fn cancel_immediately_after_start_does_not_leave_a_crash_archive() {
    let dir = tempfile::tempdir().unwrap();
    let (_events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let mut job = spec("session-1", Termination::CancelClosure);
    job.cancel = Some(Arc::new(|_| {}));
    let id = registry.start(job, noop_launch()).unwrap();
    // 运行中的任务不是恢复候选；取消后归档同样撤销，不会留下进程崩溃记录。
    assert!(
        registry
            .list_recovery_candidates(&SessionId::new("session-1"))
            .is_empty()
    );
    registry.stop(&id, StopCause::User).unwrap();
    assert!(
        registry
            .list_recovery_candidates(&SessionId::new("session-1"))
            .is_empty()
    );
}

#[tokio::test]
async fn running_job_is_not_a_recovery_candidate_and_recovery_keeps_it() {
    let dir = tempfile::tempdir().unwrap();
    let (_events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let id = registry
        .start(spec("session-1", Termination::Unsupported), noop_launch())
        .unwrap();
    assert!(
        registry
            .list_recovery_candidates(&SessionId::new("session-1"))
            .is_empty()
    );
    let report = registry
        .execute_recovery(&SessionId::new("session-1"), vec![id.clone()])
        .unwrap();
    assert!(report.attempts.is_empty());
    assert_eq!(report.rejected, vec![id.as_str().to_owned()]);
    assert_eq!(registry.get(&id).unwrap().status, JobStatus::Running);
}

#[tokio::test]
async fn cleanup_session_removes_the_output_file_of_a_terminal_job() {
    let dir = tempfile::tempdir().unwrap();
    let (_events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let id = registry
        .start(spec("session-1", Termination::Unsupported), noop_launch())
        .unwrap();
    let output_file = registry.get(&id).unwrap().output_file.unwrap();
    registry.append(&id, b"hello").unwrap();
    registry.finish(&id, Terminal::Completed, None);
    registry.cleanup_session(&SessionId::new("session-1"));
    assert!(registry.get(&id).is_none());
    assert!(!output_file.is_file());
}

#[tokio::test]
async fn subagent_idle_notification_carries_an_empty_task_id() {
    let dir = tempfile::tempdir().unwrap();
    let (events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let mut job = spec("session-1", Termination::CancelClosure);
    job.counts_as_subagent = true;
    job.cancel = Some(Arc::new(|_| {}));
    let id = registry.start(job, noop_launch()).unwrap();
    registry.finish(&id, Terminal::Completed, None);
    let events = events.lock().unwrap();
    let idle = events
        .iter()
        .filter(|event| event.event_type == JobEventType::Notification)
        .find(|event| event.properties["kind"] == "subagent_idle")
        .unwrap();
    assert_eq!(idle.task_id.as_str(), "");
}

#[tokio::test]
async fn cleanup_session_stops_and_removes_its_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let (_events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let id = registry
        .start(spec("session-1", Termination::Unsupported), noop_launch())
        .unwrap();
    let other = registry
        .start(spec("session-2", Termination::Unsupported), noop_launch())
        .unwrap();
    registry.cleanup_session(&SessionId::new("session-1"));
    assert!(registry.get(&id).is_none());
    assert!(registry.get(&other).is_some());
}

#[tokio::test]
async fn recovery_lists_archives_left_by_a_crash_and_rebuilds_them_on_demand() {
    let dir = tempfile::tempdir().unwrap();
    let (_events, sink) = collector();
    // 第一次登记后直接丢弃注册表，模拟进程崩溃：归档留在磁盘上，结算没有发生。
    let id = {
        let registry = TaskJobsRegistry::new(config(dir.path()), sink.clone());
        registry
            .start(spec("session-1", Termination::Unsupported), noop_launch())
            .unwrap()
    };
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let candidates = registry.list_recovery_candidates(&SessionId::new("session-1"));
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].task_id, id);
    assert_eq!(candidates[0].error_type, RecoveryErrorType::ProcessCrashed);
    assert!(candidates[0].recommended);
    let report = registry
        .execute_recovery(
            &SessionId::new("session-1"),
            vec![id.clone(), JobId::new("agent_missing")],
        )
        .unwrap();
    assert_eq!(report.attempts.len(), 1);
    assert!(report.attempts[0].recovered);
    assert_eq!(report.rejected, vec!["agent_missing".to_owned()]);
    let restored = registry.get(&id).unwrap();
    assert_eq!(restored.status, JobStatus::Failed);
    // 重建后归档撤销，同一候选不会被列出第二次。
    assert!(
        registry
            .list_recovery_candidates(&SessionId::new("session-1"))
            .is_empty()
    );
}

#[tokio::test]
async fn session_closed_event_stops_and_removes_that_sessions_jobs() {
    use codeagent_plugin_task_jobs::plugin::jobs::{TaskJobsPlugin, TaskJobsPluginConfig};
    use context_management_contracts::session::service::session::events::SessionClosedEvent;
    use context_management_contracts::session::session::events::SessionClosedPayload;
    use cordis_plugin_sdk::{PreparedPlugin, Runtime};

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let dir = tempfile::tempdir().unwrap();
    let (events, sink) = collector();
    let _events = events;
    let fiber = ctx
        .spawn(
            PreparedPlugin::prepare(
                TaskJobsPlugin,
                TaskJobsPluginConfig {
                    max_running_per_session: 2,
                    output_limit: 1024,
                    termination_grace: std::time::Duration::from_millis(100),
                    output_root: dir.path().to_path_buf(),
                    archive_root: dir.path().join("archive"),
                    recovery_grace_period: std::time::Duration::from_secs(24 * 60 * 60),
                    events: sink,
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let service = ctx
        .get::<codeagent_plugin_task_jobs::plugin::jobs::TaskJobsService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let owned = service
        .start(spec("session-1", Termination::Unsupported), noop_launch())
        .unwrap();
    let other = service
        .start(spec("session-2", Termination::Unsupported), noop_launch())
        .unwrap();
    ctx.emit::<SessionClosedEvent>(SessionClosedPayload {
        session_id: SessionId::new("session-1"),
    })
    .unwrap();
    assert!(service.get(&owned).is_none());
    assert!(service.get(&other).is_some());
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn cancel_before_the_process_handle_is_registered_still_terminates_it() {
    let dir = tempfile::tempdir().unwrap();
    let (_events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let (process, terminated) = FakeProcess::new();
    let registration = Arc::new(std::sync::Mutex::new(None));
    let sink_slot = Arc::clone(&registration);
    let id = registry
        .start(
            spec("session-1", Termination::ProcessTree),
            Box::new(move |context| {
                *sink_slot.lock().unwrap() = Some(context.process);
                Ok(())
            }),
        )
        .unwrap();
    // 句柄尚未登记时取消：任务保持未结算，等待句柄登记后终止。
    registry.stop(&id, StopCause::User).unwrap();
    assert_eq!(registry.get(&id).unwrap().status, JobStatus::Running);
    let registration = registration.lock().unwrap().take().unwrap();
    registration.register(process);
    tokio::task::yield_now().await;
    assert!(terminated.load(Ordering::Acquire));
    let view = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let view = registry.get(&id).unwrap();
            if view.status.is_terminal() {
                break view;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(view.status, JobStatus::Terminated);
}

#[tokio::test]
async fn cleanup_session_releases_the_output_of_a_job_still_being_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let (_events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let (process, _terminated) = FakeProcess::new();
    let id = registry
        .start(
            spec("session-1", Termination::ProcessTree),
            Box::new(move |context| {
                context.process.register(process);
                Ok(())
            }),
        )
        .unwrap();
    registry.append(&id, b"hello").unwrap();
    let output_file = registry.get(&id).unwrap().output_file.unwrap();
    registry.cleanup_session(&SessionId::new("session-1"));
    tokio::task::yield_now().await;
    assert!(registry.get(&id).is_none());
    assert!(
        !output_file.is_file(),
        "output of a stopped job must be released after it settles"
    );
}
