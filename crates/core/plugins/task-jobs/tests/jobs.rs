//! 任务注册表的行为：登记、输出、停止、配额与会话清理。

use codeagent_plugin_task_jobs::plugin::jobs::TaskJobsRegistry;
use context_management_contracts::EventEnvelope;
use core_contracts::SessionId;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use task_jobs_contracts::{
    JobEvent, JobEventType, JobId, JobKind, JobLaunch, JobSpec, JobStatus, JobsError, OutputMode,
    ProcessRegistration, StopCause, StopResult, TaskJobs, Terminal, Termination,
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
        enabled: true,
        max_running_per_session: 2,
        output_limit: 1024,
        termination_grace: std::time::Duration::from_millis(100),
        output_root: dir.to_path_buf(),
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
        attributes: Default::default(),
        is_resume: false,
        foreground: false,
        task_id: None,
        termination,
        cancel: None,
        output: OutputMode::Append,
        output_limit: None,
        liveness: Default::default(),
    }
}

/// 以前台形态登记的受管任务。
fn foreground_spec(owner: &str) -> JobSpec {
    let mut job = spec(owner, Termination::Unsupported);
    job.foreground = true;
    job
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

/// 指定编号的任务收场后，同一编号可以再登记：旧记录被替换，新一轮带 `is_resume`，
/// 输出文件按登记语义重建（内容属于新一轮），会话名册不出现重复行。
#[tokio::test]
async fn re_registering_a_settled_explicit_task_id_replaces_the_record() {
    let dir = tempfile::tempdir().unwrap();
    let (events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let mut first = spec("session-1", Termination::Unsupported);
    first.task_id = Some(JobId::new("agent-x"));
    let id = registry.start(first, noop_launch()).unwrap();
    assert_eq!(id, JobId::new("agent-x"));
    // 第一轮写过输出并结算。
    registry.append(&id, b"READY\n").unwrap();
    registry.finish(&id, Terminal::Completed, Some("round one".to_owned()));

    let mut second = spec("session-1", Termination::Unsupported);
    second.task_id = Some(JobId::new("agent-x"));
    let reopened = registry.start(second, noop_launch()).unwrap();
    assert_eq!(
        reopened, id,
        "the same explicit id is reused for the new round"
    );

    // 新一轮在运行中：状态回到 Running，事件带 is_resume，名册只有一行。
    assert_eq!(registry.get(&id).unwrap().status, JobStatus::Running);
    let jobs = registry.list(&SessionId::new("session-1"));
    assert_eq!(jobs.len(), 1);
    {
        let events = events.lock().unwrap();
        let started: Vec<_> = events
            .iter()
            .filter(|event| event.event_type == JobEventType::Started)
            .collect();
        assert_eq!(started.len(), 2);
        assert!(started[0].properties.get("is_resume").is_none());
        assert_eq!(started[1].properties["is_resume"], true);
        assert_eq!(started[1].task_id, id);
    }

    // 输出文件被重建：第二轮的读者只看到本轮内容，不会读到上一轮的旧值。
    let output = jobs[0]
        .output_file
        .as_ref()
        .expect("the reopened task keeps an output file")
        .clone();
    let content = std::fs::read_to_string(&output).unwrap();
    assert_eq!(
        content, "",
        "the output file is recreated for the new round"
    );
    registry.append(&id, b"received\n").unwrap();
    let content = std::fs::read_to_string(&output).unwrap();
    assert_eq!(content, "received\n");

    // 新一轮正常收场：终态与通知属于这一轮。
    registry.finish(&id, Terminal::Completed, Some("round two".to_owned()));
    assert_eq!(registry.get(&id).unwrap().status, JobStatus::Completed);
    let events = events.lock().unwrap();
    let notifications: Vec<_> = events
        .iter()
        .filter(|event| event.event_type == JobEventType::Notification)
        .collect();
    assert_eq!(notifications.len(), 2);
    assert_eq!(notifications[1].properties["summary"], "round two");
}

/// 仍在运行（含停止中）的指定编号不能被替换：那一轮还没收场，静默替换会让两个生产方
/// 写同一条记录。
#[tokio::test]
async fn re_registering_a_running_explicit_task_id_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let (_events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let mut first = spec("session-1", Termination::Unsupported);
    first.task_id = Some(JobId::new("agent-x"));
    let id = registry.start(first, noop_launch()).unwrap();

    let mut second = spec("session-1", Termination::Unsupported);
    second.task_id = Some(JobId::new("agent-x"));
    let error = registry
        .start(second, noop_launch())
        .expect_err("a running explicit id cannot be replaced");
    assert!(matches!(error, JobsError::InvalidSpec));
    assert_eq!(registry.get(&id).unwrap().status, JobStatus::Running);
    assert_eq!(registry.list(&SessionId::new("session-1")).len(), 1);
}

/// 前台形态收场后同样可以按原编号转后台重开：同步子代理被唤醒时就是这条路径。
#[tokio::test]
async fn a_settled_foreground_task_id_can_reopen_as_background() {
    let dir = tempfile::tempdir().unwrap();
    let (_events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let mut first = foreground_spec("session-1");
    first.task_id = Some(JobId::new("agent-y"));
    let id = registry.start(first, noop_launch()).unwrap();
    registry.finish(&id, Terminal::Completed, None);
    assert_eq!(registry.get(&id).unwrap().status, JobStatus::Completed);

    let mut second = spec("session-1", Termination::Unsupported);
    second.task_id = Some(JobId::new("agent-y"));
    let reopened = registry.start(second, noop_launch()).unwrap();
    assert_eq!(reopened, id);
    assert_eq!(registry.get(&id).unwrap().status, JobStatus::Running);
    // 前台形态登记没有输出文件，重开为后台后按新一轮创建。
    assert!(
        registry.list(&SessionId::new("session-1"))[0]
            .output_file
            .as_ref()
            .is_some_and(|path| path.is_file())
    );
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
async fn started_event_carries_tool_call_turn_and_resume_flag() {
    let dir = tempfile::tempdir().unwrap();
    let (events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let mut job = spec("session-1", Termination::Unsupported);
    job.is_resume = true;
    job.parent_session_id = Some(SessionId::new("parent-1"));
    let mut attributes = serde_json::Map::new();
    attributes.insert("agent_type".into(), "general-purpose".into());
    attributes.insert("prompt".into(), "do it".into());
    job.tool_call = Some(task_jobs_contracts::ToolCallRef {
        tool_use_id: "call-1".to_owned(),
        task_type: Some("local_agent".to_owned()),
        turn_id: Some(core_contracts::TurnId::new("turn-1")),
        attributes,
    });
    let id = registry.start(job, noop_launch()).unwrap();
    let events = events.lock().unwrap();
    let started = &events[0];
    assert_eq!(started.event_type, JobEventType::Started);
    assert_eq!(started.task_id, id);
    assert_eq!(started.session_id, SessionId::new("session-1"));
    assert_eq!(started.parent_session_id, Some(SessionId::new("parent-1")));
    assert!(!started.acknowledged);
    assert_eq!(started.properties["task_type"], "local_agent");
    assert_eq!(started.properties["turn_id"], "turn-1");
    assert_eq!(started.properties["is_resume"], true);
    assert_eq!(started.properties["agent_type"], "general-purpose");
    assert_eq!(started.properties["prompt"], "do it");
    assert_eq!(started.properties["_jobs_parent_session_id"], "parent-1");
    assert!(started.properties.get("_jobs_acknowledged").is_none());
}

#[tokio::test]
async fn progress_event_carries_usage_and_summary() {
    let dir = tempfile::tempdir().unwrap();
    let (events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let id = registry
        .start(spec("session-1", Termination::Unsupported), noop_launch())
        .unwrap();
    registry.report_progress(
        &id,
        task_jobs_contracts::ProgressReport {
            description: Some("analyzing".to_owned()),
            last_tool_name: Some("Read".to_owned()),
            usage: Some(task_jobs_contracts::Usage {
                total_tokens: 3000,
                tool_uses: 8,
                duration_ms: 45000,
            }),
            summary: Some("still working".to_owned()),
            attributes: [(
                String::from("steps"),
                serde_json::json!([{ "step": 1, "name": "collect" }]),
            )]
            .into_iter()
            .collect(),
        },
    );
    registry.finish(&id, Terminal::Completed, None);
    let events = events.lock().unwrap();
    let progress = events
        .iter()
        .find(|event| event.event_type == JobEventType::Progress)
        .unwrap();
    assert_eq!(progress.properties["description"], "analyzing");
    assert_eq!(progress.properties["last_tool_name"], "Read");
    assert_eq!(progress.properties["summary"], "still working");
    assert_eq!(progress.properties["usage"]["total_tokens"], 3000);
    assert_eq!(progress.properties["usage"]["tool_uses"], 8);
    assert_eq!(progress.properties["usage"]["duration_ms"], 45000);
    assert_eq!(progress.properties["steps"][0]["step"], 1);
    let notification = events
        .iter()
        .find(|event| event.event_type == JobEventType::Notification)
        .unwrap();
    assert_eq!(notification.properties["usage"]["total_tokens"], 3000);
    assert_eq!(notification.properties["summary"], "test job completed");
}

#[tokio::test]
async fn acknowledged_job_notification_is_flagged_for_the_runtime() {
    let dir = tempfile::tempdir().unwrap();
    let (events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let id = registry
        .start(spec("session-1", Termination::Unsupported), noop_launch())
        .unwrap();
    assert!(registry.acknowledge(&id));
    assert!(!registry.acknowledge(&id));
    registry.finish(&id, Terminal::Completed, Some("done".to_owned()));
    let events = events.lock().unwrap();
    let notification = events
        .iter()
        .find(|event| event.event_type == JobEventType::Notification)
        .unwrap();
    assert!(notification.acknowledged);
    assert_eq!(notification.properties["_jobs_acknowledged"], true);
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
async fn disabled_registry_rejects_new_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let (_events, sink) = collector();
    let mut settings = config(dir.path());
    settings.enabled = false;
    let registry = TaskJobsRegistry::new(settings, sink);
    let error = registry
        .start(spec("session-1", Termination::Unsupported), noop_launch())
        .unwrap_err();
    assert!(matches!(error, JobsError::Unavailable));
    assert!(registry.list(&SessionId::new("session-1")).is_empty());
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
}

#[tokio::test]
async fn start_is_rejected_when_the_capability_is_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let (_events, sink) = collector();
    let mut config = config(dir.path());
    config.enabled = false;
    let registry = TaskJobsRegistry::new(config, sink);
    let error = registry
        .start(spec("session-1", Termination::Unsupported), noop_launch())
        .unwrap_err();
    assert!(matches!(error, JobsError::Unavailable));
    assert!(registry.list(&SessionId::new("session-1")).is_empty());
}

#[tokio::test]
async fn failed_launch_withdraws_the_record() {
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
async fn session_closed_event_stops_and_removes_that_sessions_jobs() {
    use codeagent_plugin_task_jobs::plugin::jobs::{TaskJobsPlugin, TaskJobsPluginConfig};
    use context_management_contracts::session::service::session::events::SessionClosedEvent;
    use context_management_contracts::session::session::events::{
        SessionCloseReason, SessionClosedPayload,
    };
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
                    activity: Default::default(),
                    enabled: true,
                    max_running_per_session: 2,
                    output_limit: 1024,
                    termination_grace: std::time::Duration::from_millis(100),
                    output_root: dir.path().to_path_buf(),
                    events: sink,
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let jobs = ctx
        .get::<codeagent_plugin_task_jobs::plugin::jobs::TaskJobsService>()
        .unwrap()
        .call(|jobs, _| jobs.registry().clone())
        .unwrap();
    let owned = jobs
        .start(spec("session-1", Termination::Unsupported), noop_launch())
        .unwrap();
    let other = jobs
        .start(spec("session-2", Termination::Unsupported), noop_launch())
        .unwrap();
    ctx.emit::<SessionClosedEvent>(
        EventEnvelope::new(
            "00000000-0000-7000-8000-000000000000",
            "test",
            "1970-01-01T00:00:00.000Z",
            SessionClosedPayload {
                cwd: None,
                reason: SessionCloseReason::UserRequest,
                parent_session_id: None,
                parent_type: None,
            },
        )
        .with_session_id("session-1"),
    )
    .unwrap();
    assert!(jobs.get(&owned).is_none());
    assert!(jobs.get(&other).is_some());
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

/// 注册表拥有的键不能被工具自定义属性覆盖；违规的登记请求被拒绝且不留记录。
#[tokio::test]
async fn start_rejects_attributes_that_shadow_registry_keys() {
    let dir = tempfile::tempdir().unwrap();
    let (events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let mut job = spec("session-1", Termination::Unsupported);
    job.attributes
        .insert("task_id".to_owned(), serde_json::json!("forged"));
    let error = registry.start(job, noop_launch()).unwrap_err();
    assert!(matches!(error, JobsError::InvalidSpec));
    assert!(registry.list(&SessionId::new("session-1")).is_empty());
    assert!(events.lock().unwrap().is_empty());
}

/// 违规的进度上报被忽略：不发事件、不记录用量；合法上报照常。
#[tokio::test]
async fn progress_with_reserved_attribute_keys_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let (events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let id = registry
        .start(spec("session-1", Termination::Unsupported), noop_launch())
        .unwrap();
    registry.report_progress(
        &id,
        task_jobs_contracts::ProgressReport {
            usage: Some(task_jobs_contracts::Usage {
                total_tokens: 99,
                tool_uses: 9,
                duration_ms: 999,
            }),
            attributes: [(String::from("task_id"), serde_json::json!("forged"))]
                .into_iter()
                .collect(),
            ..Default::default()
        },
    );
    {
        let events = events.lock().unwrap();
        assert!(
            events
                .iter()
                .all(|event| event.event_type != JobEventType::Progress),
            "a report with reserved keys must not be published"
        );
    }
    // 被拒绝的上报没有记下用量：完成通知只带运行时长。
    registry.finish(&id, Terminal::Completed, None);
    let events = events.lock().unwrap();
    let notification = events
        .iter()
        .find(|event| event.event_type == JobEventType::Notification)
        .unwrap();
    assert_eq!(notification.properties["usage"]["total_tokens"], 0);
    assert!(notification.properties.get("task_id").is_some());
    assert_eq!(notification.properties["task_id"], id.as_str());
}

/// 登记时的自定义属性同时出现在 started 与 notification 上，工具不必在两处各报一次。
#[tokio::test]
async fn spec_attributes_are_carried_by_started_and_notification() {
    let dir = tempfile::tempdir().unwrap();
    let (events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let mut job = spec("session-1", Termination::Unsupported);
    job.attributes
        .insert("ticket".to_owned(), serde_json::json!("OPS-1"));
    let id = registry.start(job, noop_launch()).unwrap();
    registry.finish(&id, Terminal::Completed, None);
    let events = events.lock().unwrap();
    for event_type in [JobEventType::Started, JobEventType::Notification] {
        let event = events
            .iter()
            .find(|event| event.event_type == event_type)
            .unwrap();
        assert_eq!(event.properties["ticket"], "OPS-1", "{event_type:?}");
    }
}

#[tokio::test]
async fn a_foreground_registration_is_listed_and_emits_the_started_event() {
    let dir = tempfile::tempdir().unwrap();
    let (events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let owner = SessionId::new("session-1");
    let id = registry
        .start(foreground_spec("session-1"), noop_launch())
        .unwrap();

    // 前台任务与后台任务一样对外可见，调用方从登记起就能在任务列表里看到它。
    assert_eq!(registry.list(&owner).len(), 1);
    assert_eq!(registry.list_all().len(), 1);
    assert_eq!(registry.get(&id).unwrap().status, JobStatus::Foreground);

    let events = events.lock().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_type, JobEventType::Started);
    assert_eq!(events[0].task_id, id);
}

#[tokio::test]
async fn a_foreground_task_notifies_with_the_foreground_flag_when_it_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let (events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let id = registry
        .start(foreground_spec("session-1"), noop_launch())
        .unwrap();

    registry.finish(&id, Terminal::Completed, Some("done".to_owned()));

    // 登记时的启动事件加一条完成通知；完成通知带前台标记，运行时据此不把结果
    // 作为新输入投递给模型。
    let events = events.lock().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].event_type, JobEventType::Started);
    assert_eq!(events[1].event_type, JobEventType::Notification);
    assert_eq!(events[1].task_id, id);
    assert_eq!(events[1].properties["status"], "completed");
    assert_eq!(events[1].properties["foreground"], true);
}

#[tokio::test]
async fn promoting_a_foreground_task_keeps_its_id_and_emits_no_second_started_event() {
    let dir = tempfile::tempdir().unwrap();
    let (events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let owner = SessionId::new("session-1");
    let id = registry
        .start(foreground_spec("session-1"), noop_launch())
        .unwrap();

    registry.promote(&id).unwrap();

    // 转后台沿用原编号，只把形态从「前台」改为「后台」，不重发启动事件。
    assert_eq!(registry.list(&owner).len(), 1);
    assert_eq!(registry.get(&id).unwrap().id, id);
    assert_eq!(registry.get(&id).unwrap().status, JobStatus::Running);
    let events = events.lock().unwrap();
    assert_eq!(events.len(), 1, "only the registration event exists");
    assert_eq!(events[0].event_type, JobEventType::Started);
}

#[tokio::test]
async fn a_promoted_task_no_longer_notifies_as_foreground() {
    /// 生产方指定编号的登记请求。
    fn id_spec(owner: &str, task_id: &str) -> JobSpec {
        let mut job = spec(owner, Termination::Unsupported);
        job.task_id = Some(JobId::new(task_id));
        job
    }

    #[tokio::test]
    async fn a_producer_supplied_task_id_is_used_as_is() {
        let dir = tempfile::tempdir().unwrap();
        let (_events, sink) = collector();
        let registry = TaskJobsRegistry::new(config(dir.path()), sink);
        let owner = SessionId::new("session-1");

        let id = registry
            .start(id_spec("session-1", "a1b2c3d4e"), noop_launch())
            .unwrap();

        assert_eq!(id.as_str(), "a1b2c3d4e");
        assert_eq!(registry.get(&id).unwrap().id, id);
        assert!(registry.list(&owner).iter().any(|view| view.id == id));
        // 输出文件沿用同一编号。
        assert!(dir.path().join("a1b2c3d4e.log").exists());
    }

    #[tokio::test]
    async fn a_generated_task_id_still_works_when_none_is_supplied() {
        let dir = tempfile::tempdir().unwrap();
        let (_events, sink) = collector();
        let registry = TaskJobsRegistry::new(config(dir.path()), sink);

        let id = registry
            .start(spec("session-1", Termination::Unsupported), noop_launch())
            .unwrap();

        assert!(id.as_str().starts_with("test_"), "{}", id.as_str());
    }

    #[tokio::test]
    async fn an_invalid_producer_supplied_task_id_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let (_events, sink) = collector();
        let registry = TaskJobsRegistry::new(config(dir.path()), sink);
        let owner = SessionId::new("session-1");

        for invalid in ["../escape", "has space", ""] {
            let error = registry
                .start(id_spec("session-1", invalid), noop_launch())
                .unwrap_err();
            assert_eq!(error.to_string(), "task spec is invalid", "{invalid:?}");
        }

        assert!(registry.list(&owner).is_empty());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn a_duplicate_producer_supplied_task_id_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let (_events, sink) = collector();
        let registry = TaskJobsRegistry::new(config(dir.path()), sink);

        let first = registry
            .start(id_spec("session-1", "shared_id"), noop_launch())
            .unwrap();

        let error = registry
            .start(id_spec("session-2", "shared_id"), noop_launch())
            .unwrap_err();

        assert_eq!(error.to_string(), "task spec is invalid");
        // 首个登记不被重复请求影响。
        assert_eq!(registry.get(&first).unwrap().id, first);
    }

    let dir = tempfile::tempdir().unwrap();
    let (events, sink) = collector();
    let registry = TaskJobsRegistry::new(config(dir.path()), sink);
    let id = registry
        .start(foreground_spec("session-1"), noop_launch())
        .unwrap();
    registry.promote(&id).unwrap();

    registry.finish(&id, Terminal::Completed, None);

    let events = events.lock().unwrap();
    let notification = events
        .iter()
        .find(|event| event.event_type == JobEventType::Notification)
        .unwrap();
    assert_eq!(notification.properties["foreground"], false);
}

#[tokio::test]
async fn removed_process_still_holds_activity_until_actual_exit_after_stop_grace() {
    use codeagent_plugin_task_jobs::plugin::jobs::{
        JobActivity, TaskJobsPlugin, TaskJobsPluginConfig, TaskJobsService,
    };
    use cordis_plugin_sdk::{PreparedPlugin, Runtime};
    struct SlowExit(tokio::sync::Notify);
    impl task_jobs_contracts::ProcessRange for SlowExit {
        fn wait(&self) -> futures_util::future::BoxFuture<'_, std::io::Result<Option<i32>>> {
            Box::pin(async {
                self.0.notified().await;
                Ok(Some(0))
            })
        }
        fn terminate(&self) -> futures_util::future::BoxFuture<'_, std::io::Result<()>> {
            Box::pin(async { Ok(()) })
        }
    }
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let dir = tempfile::tempdir().unwrap();
    let (events, sink) = collector();
    let activity = JobActivity::default();
    let cfg = TaskJobsPluginConfig {
        activity: activity.clone(),
        enabled: true,
        max_running_per_session: 2,
        output_limit: 1024,
        termination_grace: std::time::Duration::ZERO,
        output_root: dir.path().to_path_buf(),
        events: sink,
    };
    let fiber = ctx
        .spawn(PreparedPlugin::prepare(TaskJobsPlugin, cfg).unwrap())
        .await
        .unwrap();
    let jobs = ctx
        .get::<TaskJobsService>()
        .unwrap()
        .call(|jobs, _| jobs.registry().clone())
        .unwrap();
    let process = Arc::new(SlowExit(tokio::sync::Notify::new()));
    let handle = process.clone();
    let id = jobs
        .start(
            spec("late", Termination::ProcessTree),
            Box::new(move |ctx| {
                ctx.process.register(handle);
                Ok(())
            }),
        )
        .unwrap();
    jobs.cleanup_session(&SessionId::new("late"));
    assert!(jobs.get(&id).is_none());
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while !events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.event_type == task_jobs_contracts::JobEventType::Notification)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(activity.live_count(), Some(1));
    process.0.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while activity.live_count() != Some(0) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    fiber.dispose().await.unwrap();
}
