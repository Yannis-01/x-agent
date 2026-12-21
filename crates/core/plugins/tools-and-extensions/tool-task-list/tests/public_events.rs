//! 待办事件由本插件登记后，经事件总线发布与迁移前形状一致的公开事件。

use agent_event_journal::{EventJournal, EventView};
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_plugin_framework::EventScopesPlugin;
use codeagent_plugin_sdk_integration::plugin::public_events::{
    PublicEventAdapterConfig, PublicEventAdaptersPlugin,
};
use codeagent_plugin_sdk_integration::sse_event_bus::{
    EventBusOptions, PublicEventCatalog, SseEventBusConfig, SseEventBusPlugin,
};
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use codeagent_plugin_tool_task_list::{
    TaskListConfig, TaskListEvent, TaskListPlugin, TodoUpdated, TodoUpdatedItem,
    TodoUpdatedProperties,
};
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use core_runtime_services::event_scopes::{
    EventScopesService, SessionVisibility, normalize_workspace,
};
use observability_service_contracts::OperationRecorder;
use serde_json::json;
use std::{num::NonZeroUsize, sync::Arc, time::Duration};
use tool_execution_contracts::{
    ToolAuthority, ToolRegistrationOptions, ToolRegistrationOwner, ToolSourceId,
};

fn limits() -> ToolRuntimeLimits {
    let n = |v| NonZeroUsize::new(v).unwrap();
    ToolRuntimeLimits {
        max_json_depth: n(32),
        cancellation_poll: Duration::from_millis(2),
        progress_interval: Duration::from_millis(20),
        governance_timeout: Some(Duration::from_secs(2)),
    }
}

fn recorder() -> OperationRecorder {
    use std::sync::OnceLock;
    static HOST: OnceLock<OperationRecordsHost> = OnceLock::new();
    HOST.get_or_init(|| {
        let n = |v| NonZeroUsize::new(v).unwrap();
        OperationRecordsHost::new(OperationRecordLimits {
            max_operations: n(256),
            max_active: n(128),
            max_marks: n(32),
            max_query: n(256),
            max_storage_bytes: n(4 * 1024 * 1024),
        })
        .unwrap()
    })
    .recorder()
}

fn registration(source: &str) -> ToolRegistrationOptions {
    ToolRegistrationOptions::new(
        ToolRegistrationOwner::new(),
        ToolSourceId::new(source).expect("valid tool source"),
    )
}

/// 挂载公开事件宿主与工具运行时，再激活任务列表插件。
async fn mount(
    task_root: &std::path::Path,
) -> (
    Runtime,
    Arc<EventJournal>,
    EventScopesService,
    cordis_plugin_sdk::FiberHandle,
) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let scopes_plugin = context.plugin(EventScopesPlugin, ()).await.unwrap();
    scopes_plugin.ready().await.unwrap();
    let scopes = context
        .get::<EventScopesService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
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

    let authority = Arc::new(ToolAuthority::new());
    let host = Arc::new(
        ToolRuntimeHost::new(
            Arc::clone(&authority),
            limits(),
            tokio::runtime::Handle::current(),
            recorder(),
        )
        .unwrap(),
    );
    context
        .spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host).unwrap())
        .await
        .unwrap();
    let plugin = context
        .plugin(
            TaskListPlugin,
            TaskListConfig {
                read_env: None,
                task_root: task_root.to_path_buf(),
                scope: authority.root_scope(),
                registrations: (0..5)
                    .map(|_| registration("codeagent/tool/task-list"))
                    .collect(),
            },
        )
        .await
        .unwrap();
    plugin.ready().await.unwrap();
    (runtime, journal, scopes, plugin)
}

#[tokio::test]
async fn registers_todo_mappings_and_publishes_public_events() {
    let dir = tempfile::tempdir().unwrap();
    let (runtime, journal, scopes, _plugin) = mount(dir.path()).await;
    let context = runtime.context();
    let workspace = normalize_workspace(
        &std::env::temp_dir()
            .join("sse-merge-todo")
            .to_string_lossy(),
    )
    .unwrap();
    let _session = scopes
        .0
        .bind_session("bound", &workspace, 1, SessionVisibility::Public)
        .unwrap();
    let properties = |session_id: &str| TodoUpdatedProperties {
        session_id: session_id.into(),
        todos: vec![TodoUpdatedItem {
            id: Some("1".into()),
            content: "Write tests".into(),
            status: "pending".into(),
            priority: "medium".into(),
            created_by: Some("agent".into()),
            owner: None,
        }],
    };
    let envelope = TodoUpdated::envelope(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21".into(),
        "2026-12-08T02:08:00.407Z".into(),
        "bound",
        properties("bound"),
    );
    context.parallel::<TodoUpdated>(envelope).await.unwrap();
    let records = journal
        .read(&EventView::workspace(workspace), 0, 64)
        .unwrap()
        .records;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].event.event_type, "todo.updated");
    assert_eq!(
        records[0].event.payload,
        json!({
            "sessionID": "bound",
            "todos": [{
                "id": "1",
                "content": "Write tests",
                "status": "pending",
                "priority": "medium",
                "createdBy": "agent",
            }],
        }),
        "the public payload is exactly the event schema"
    );
    let unbound = TodoUpdated::envelope(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e22".into(),
        "2026-12-08T02:08:00.408Z".into(),
        "unbound",
        properties("unbound"),
    );
    let _ = context.parallel::<TodoUpdated>(unbound).await;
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
