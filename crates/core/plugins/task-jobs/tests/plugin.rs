//! 通过真实运行时装载插件，检验服务发布与退役时的收尾。

use codeagent_plugin_task_jobs::plugin::jobs::{TaskJobsPlugin, TaskJobsPluginConfig};
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use core_contracts::SessionId;
use std::sync::{Arc, Mutex};
use task_jobs_contracts::{
    JobEvent, JobEventType, JobKind, JobSpec, OutputMode, StopCause, TaskJobs, Termination,
};

fn collector() -> (Arc<Mutex<Vec<JobEvent>>>, task_jobs_contracts::JobEvents) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let events_fn: task_jobs_contracts::JobEvents =
        Arc::new(move |event| sink.lock().unwrap().push(event));
    (events, events_fn)
}

fn config(dir: &std::path::Path, events: task_jobs_contracts::JobEvents) -> TaskJobsPluginConfig {
    TaskJobsPluginConfig {
        activity: Default::default(),
        enabled: true,
        max_running_per_session: 2,
        output_limit: 1024,
        termination_grace: std::time::Duration::from_millis(100),
        output_root: dir.to_path_buf(),
        events,
    }
}

/// 一个可取消的任务：生产方登记取消闭包，退役时由注册表调用。
fn cancellable_spec(owner: &str, cancelled: Arc<Mutex<bool>>) -> JobSpec {
    let flag = cancelled;
    JobSpec {
        kind: JobKind::Managed,
        label: "plugin lifecycle job".to_owned(),
        owner: SessionId::new(owner),
        parent_session_id: None,
        owning_turn: None,
        tool_call: None,
        attributes: Default::default(),
        is_resume: false,
        foreground: false,
        task_id: None,
        termination: Termination::CancelClosure,
        cancel: Some(Arc::new(move |cause| {
            assert_eq!(cause, StopCause::System);
            *flag.lock().unwrap() = true;
        })),
        output: OutputMode::Append,
        output_limit: None,
        liveness: Default::default(),
    }
}

/// 用给定配置装载插件，返回上下文与退役句柄；两者必须来自同一个运行时。
async fn load(
    dir: &std::path::Path,
    events: task_jobs_contracts::JobEvents,
) -> (cordis_plugin_sdk::Context, cordis_plugin_sdk::FiberHandle) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let fiber = context
        .spawn(PreparedPlugin::prepare(TaskJobsPlugin, config(dir, events)).unwrap())
        .await
        .unwrap();
    (context, fiber)
}

#[tokio::test]
async fn retirement_stops_running_jobs_and_reports_the_stop() {
    let dir = tempfile::tempdir().unwrap();
    let (events, sink) = collector();
    let (context, fiber) = load(dir.path(), sink).await;
    let service = context
        .get::<codeagent_plugin_task_jobs::plugin::jobs::TaskJobsService>()
        .expect("the registry service is published");
    let cancelled = Arc::new(Mutex::new(false));
    let id = service
        .call(|jobs, _| {
            jobs.registry().start(
                cancellable_spec("session-1", cancelled.clone()),
                Box::new(|_| Ok(())),
            )
        })
        .unwrap()
        .unwrap();
    assert_eq!(
        service
            .call(|jobs, _| jobs.registry().list(&SessionId::new("session-1")))
            .unwrap()
            .len(),
        1
    );

    let report = fiber.dispose().await.unwrap();
    assert!(report.cleanup_failures.is_empty());
    let stopped = events.lock().unwrap();
    assert!(
        stopped
            .iter()
            .any(|event| event.task_id == id && event.event_type == JobEventType::Notification),
        "retirement must notify the stopped task"
    );
    assert!(
        *cancelled.lock().unwrap(),
        "retirement must reach the cancel closure"
    );
}

#[tokio::test]
async fn jobs_of_a_closed_session_are_removed_with_their_owner() {
    let dir = tempfile::tempdir().unwrap();
    let (_events, sink) = collector();
    let (context, fiber) = load(dir.path(), sink).await;
    let service = context
        .get::<codeagent_plugin_task_jobs::plugin::jobs::TaskJobsService>()
        .unwrap();
    let owner = SessionId::new("session-2");
    service
        .call(|jobs, _| {
            jobs.registry().start(
                cancellable_spec("session-2", Arc::new(Mutex::new(false))),
                Box::new(|_| Ok(())),
            )
        })
        .unwrap()
        .unwrap();

    service
        .call(|jobs, _| jobs.registry().cleanup_session(&owner))
        .unwrap();
    assert!(
        service
            .call(|jobs, _| jobs.registry().list(&owner))
            .unwrap()
            .is_empty()
    );
    assert!(report_is_clean(fiber).await);
}

async fn report_is_clean(fiber: cordis_plugin_sdk::FiberHandle) -> bool {
    fiber.dispose().await.unwrap().cleanup_failures.is_empty()
}

#[tokio::test]
async fn ut_visible_foreground_jobs_keep_the_host_alive() {
    let dir = tempfile::tempdir().unwrap();
    let (_, sink) = collector();
    let config = config(dir.path(), sink);
    let activity = config.activity.clone();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let fiber = context
        .spawn(PreparedPlugin::prepare(TaskJobsPlugin, config).unwrap())
        .await
        .unwrap();
    let service = context
        .get::<codeagent_plugin_task_jobs::plugin::jobs::TaskJobsService>()
        .unwrap();
    let mut spec = cancellable_spec("session-1", Arc::new(Mutex::new(false)));
    spec.foreground = true;
    let id = service
        .call(|jobs, _| jobs.registry().start(spec, Box::new(|_| Ok(()))))
        .unwrap()
        .unwrap();
    assert_eq!(
        service
            .call(|jobs, _| jobs.registry().list_all())
            .unwrap()
            .len(),
        1
    );
    assert_eq!(activity.live_count(), Some(1));
    service
        .call(|jobs, _| {
            jobs.registry()
                .finish(&id, task_jobs_contracts::Terminal::Completed, None)
        })
        .unwrap();
    assert_eq!(activity.live_count(), Some(0));
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn job_lease_blocks_cleanup_through_notification_and_rolls_back_failed_admission() {
    use task_jobs_contracts::{JobsError, Terminal};
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path(), collector().1);
    let activity = config.activity.clone();
    let held = Arc::new(());
    let guard = held.clone();
    activity.protect_sessions(move |owner| {
        (owner.as_str() != "archiving").then(|| Box::new(guard.clone()) as Box<dyn Send + Sync>)
    });
    let observed = activity.clone();
    config.events = Arc::new(move |event| {
        if event.event_type == JobEventType::Notification {
            assert!(observed.live_count().is_some_and(|count| count > 0));
        }
    });
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let fiber = context
        .spawn(PreparedPlugin::prepare(TaskJobsPlugin, config).unwrap())
        .await
        .unwrap();
    let service = context
        .get::<codeagent_plugin_task_jobs::plugin::jobs::TaskJobsService>()
        .unwrap();
    let registry = service.call(|jobs, _| jobs.registry().clone()).unwrap();
    let spec = |owner: &str| cancellable_spec(owner, Arc::new(Mutex::new(false)));
    assert!(matches!(
        registry.start(
            spec("archiving"),
            Box::new(|_| panic!("launch under cleanup"))
        ),
        Err(JobsError::Unavailable)
    ));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    assert!(
        registry
            .start(spec("admitted"), Box::new(|_| Err(JobsError::Unavailable)))
            .is_err()
    );
    assert_eq!(activity.live_count(), Some(0));
    assert_eq!(Arc::strong_count(&held), 2);
    let ids = (0..64)
        .map(|i| {
            registry
                .start(spec(&format!("s-{i}")), Box::new(|_| Ok(())))
                .unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(activity.live_count(), Some(64));
    assert_eq!(Arc::strong_count(&held), 66);
    for (index, id) in ids.iter().rev().enumerate() {
        registry.finish(id, Terminal::Completed, None);
        registry.finish(id, Terminal::Completed, None);
        assert_eq!(activity.live_count(), Some(63 - index));
        assert_eq!(Arc::strong_count(&held), 65 - index);
    }
    assert!(report_is_clean(fiber).await);
}
