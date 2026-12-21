//! 任务事件由本插件登记后，经事件总线发布统一信封形态的公开事件记录。

use codeagent_plugin_plugin_framework::EventScopesPlugin;
use codeagent_plugin_sdk_integration::plugin::public_events::{
    PublicEventAdapterConfig, PublicEventAdaptersPlugin,
};
use codeagent_plugin_sdk_integration::sse_event_bus::{
    EventBusOptions, PublicEventCatalog, SseEventBusConfig, SseEventBusPlugin, SseEventBusService,
};
use codeagent_plugin_task_jobs::plugin::jobs::{
    TaskJobsPlugin, TaskJobsPluginConfig, TaskNotification, TaskNotificationProperties,
    TaskProgress, TaskProgressProperties, TaskStarted, TaskStartedProperties,
};
use cordis_plugin_sdk::Runtime;
use core_runtime_services::event_scopes::{
    EventScopesService, SessionVisibility, normalize_workspace,
};
use std::{sync::Arc, time::Duration};
use task_jobs_contracts::{EventEnvelope, TaskEvent, TaskEventRouting};

fn config(dir: &std::path::Path) -> TaskJobsPluginConfig {
    TaskJobsPluginConfig {
        activity: Default::default(),
        enabled: true,
        max_running_per_session: 2,
        output_limit: 1024,
        termination_grace: Duration::from_millis(100),
        output_root: dir.to_path_buf(),
        events: Arc::new(|_| {}),
    }
}

async fn mount_host(context: &cordis_plugin_sdk::Context) -> EventScopesService {
    let scopes_plugin = context.plugin(EventScopesPlugin, ()).await.unwrap();
    scopes_plugin.ready().await.unwrap();
    context
        .get::<EventScopesService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap()
}

async fn mount_task_plugin(
    context: &cordis_plugin_sdk::Context,
    dir: &std::path::Path,
) -> cordis_plugin_sdk::FiberHandle {
    let plugin = context.plugin(TaskJobsPlugin, config(dir)).await.unwrap();
    plugin.ready().await.unwrap();
    plugin
}

/// 下一个事件标识：按时间有序的布局，测试里只需逐次递增、互不相同。
fn next_event_id() -> String {
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("0192f0a1-7c3b-7cc8-9d2e-{sequence:012x}")
}

const TIMESTAMP: &str = "2026-12-16T00:00:00.000Z";

/// 把三条 `task.*` 业务属性分别包进统一外层；外层的会话归属取自业务属性。
fn started_event(properties: TaskStartedProperties) -> EventEnvelope<TaskStartedProperties> {
    let session_id = properties.session_id.clone();
    TaskStarted::envelope(next_event_id(), TIMESTAMP.into(), &session_id, properties)
}

fn progress_event(properties: TaskProgressProperties) -> EventEnvelope<TaskProgressProperties> {
    let session_id = properties.session_id.clone();
    TaskProgress::envelope(next_event_id(), TIMESTAMP.into(), &session_id, properties)
}

fn notification_event(
    properties: TaskNotificationProperties,
) -> EventEnvelope<TaskNotificationProperties> {
    let session_id = properties.session_id.clone();
    TaskNotification::envelope(next_event_id(), TIMESTAMP.into(), &session_id, properties)
}

#[tokio::test]
async fn registers_task_mappings_and_publishes_public_events() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let scopes = mount_host(&context).await;
    let bus_plugin = context
        .plugin(
            SseEventBusPlugin,
            SseEventBusConfig {
                catalog: PublicEventCatalog::default(),
                options: EventBusOptions::default(),
                scopes: Some(Arc::new(scopes.clone())),
                output: None,
            },
        )
        .await
        .unwrap();
    bus_plugin.ready().await.unwrap();
    let adapter = context
        .plugin(
            PublicEventAdaptersPlugin,
            PublicEventAdapterConfig::default(),
        )
        .await
        .unwrap();
    adapter.ready().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let _task_plugin = mount_task_plugin(&context, dir.path()).await;

    let workspace = normalize_workspace(
        &std::env::temp_dir()
            .join("task-public-events-workspace")
            .to_string_lossy(),
    )
    .unwrap();
    let _session = scopes
        .0
        .bind_session("bound", &workspace, 1, SessionVisibility::Public)
        .unwrap();
    let bus = context
        .get::<SseEventBusService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let mut events = bus.subscribe();

    let routing = TaskEventRouting {
        parent_session_id: Some("parent-1".into()),
        acknowledged: false,
    };
    let started = TaskStartedProperties {
        session_id: "bound".into(),
        task_id: "explore_1".into(),
        description: "review".into(),
        tool_use_id: None,
        task_type: None,
        turn_id: None,
        is_resume: None,
        attributes: [
            (
                String::from("agent_type"),
                serde_json::json!("general-purpose"),
            ),
            (String::from("parent_agent_id"), serde_json::json!("lead")),
        ]
        .into_iter()
        .collect(),
        routing: routing.clone(),
    };
    let started_expected = serde_json::to_value(&started).unwrap();
    context.emit::<TaskStarted>(started_event(started)).unwrap();
    let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.event_type, "task.started");
    assert_eq!(event.session_id.as_deref(), Some("bound"));
    // 父会话身份留在业务载荷（迁移定案 D3），记录层不再携带。
    assert_eq!(event.parent_session_id, None);
    // 信封路径的记录保持完整业务属性；对外裁剪在读侧翻译时完成。
    assert_eq!(event.payload, started_expected);
    assert_eq!(
        event.payload[TaskEventRouting::PARENT_FIELD], "parent-1",
        "the parent identity stays in the business payload: {}",
        event.payload
    );

    let progress = TaskProgressProperties {
        session_id: "bound".into(),
        task_id: "explore_1".into(),
        description: "running".into(),
        tool_use_id: None,
        usage: None,
        last_tool_name: None,
        summary: None,
        attributes: Default::default(),
        routing: routing.clone(),
    };
    let progress_expected = serde_json::to_value(&progress).unwrap();
    context
        .emit::<TaskProgress>(progress_event(progress))
        .unwrap();
    let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.event_type, "task.progress");
    assert_eq!(event.session_id.as_deref(), Some("bound"));
    assert_eq!(event.parent_session_id, None);
    assert_eq!(event.payload, progress_expected);

    let notification = TaskNotificationProperties {
        session_id: "bound".into(),
        task_id: "explore_1".into(),
        tool_use_id: None,
        status: "completed".into(),
        output_file: String::new(),
        summary: "done".into(),
        usage: None,
        foreground: Some(false),
        cancelled: None,
        settled_at_ms: None,
        attributes: [
            (
                String::from("agent_type"),
                serde_json::json!("general-purpose"),
            ),
            (String::from("parent_agent_id"), serde_json::json!("lead")),
        ]
        .into_iter()
        .collect(),
        routing,
    };
    let notification_expected = serde_json::to_value(&notification).unwrap();
    context
        .emit::<TaskNotification>(notification_event(notification))
        .unwrap();
    let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.event_type, "task.notification");
    assert_eq!(event.session_id.as_deref(), Some("bound"));
    assert_eq!(event.parent_session_id, None);
    assert_eq!(event.payload, notification_expected);
    assert_eq!(
        event.payload[TaskEventRouting::PARENT_FIELD], "parent-1",
        "the parent identity stays in the business payload: {}",
        event.payload
    );
}

#[tokio::test]
async fn task_notifications_use_bound_scopes_without_sql_or_global_fallback() {
    use agent_event_journal::{EventJournal, EventView};

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let scopes = mount_host(&context).await;
    let journal = Arc::new(EventJournal::temporary().unwrap());
    let bridge = context
        .plugin(
            SseEventBusPlugin,
            SseEventBusConfig {
                catalog: PublicEventCatalog::default(),
                output: None,
                scopes: Some(Arc::new(scopes.clone())),
                options: EventBusOptions {
                    journal: Some(journal.clone()),
                    ..Default::default()
                },
            },
        )
        .await
        .unwrap();
    bridge.ready().await.unwrap();
    let adapter = context
        .plugin(
            PublicEventAdaptersPlugin,
            PublicEventAdapterConfig::default(),
        )
        .await
        .unwrap();
    adapter.ready().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let _task_plugin = mount_task_plugin(&context, dir.path()).await;

    let workspace = normalize_workspace(
        &std::env::temp_dir()
            .join("sse-merge-task")
            .to_string_lossy(),
    )
    .unwrap();
    let _session = scopes
        .0
        .bind_session("bound", &workspace, 1, SessionVisibility::Public)
        .unwrap();
    let properties = |session_id: &str| TaskProgressProperties {
        session_id: session_id.into(),
        task_id: "task-1".into(),
        description: "running".into(),
        tool_use_id: None,
        usage: None,
        last_tool_name: None,
        summary: None,
        attributes: Default::default(),
        routing: Default::default(),
    };
    context
        .parallel::<TaskProgress>(progress_event(properties("bound")))
        .await
        .unwrap();
    let records = journal
        .read(&EventView::workspace(workspace), 0, 64)
        .unwrap()
        .records;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].event.event_type, "task.progress");
    assert_eq!(records[0].event.payload["task_id"], "task-1");
    let _ = context
        .parallel::<TaskProgress>(progress_event(properties("unbound")))
        .await;
    assert_eq!(journal.position(), 1);
    assert_eq!(
        journal
            .read(&EventView::global(None), 0, 64)
            .unwrap()
            .records
            .len(),
        1
    );
}
