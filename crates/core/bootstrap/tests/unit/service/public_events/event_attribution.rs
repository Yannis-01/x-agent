//! 来源消息与权限请求的归属：客户端按这些字段把回复归到对应的一轮。
use crate::service::context_events;
use context_management_contracts::session::MessageExt;
use context_management_contracts::{
    ToolCallId,
    session::{ConversationMessage, ConversationMessageExt, Message, MessageBlock, MessageId},
};
use serde_json::json;
use std::path::PathBuf;

use super::super::{ServiceSession, ServiceSessions, complete_message_id};

/// 一条带指定标识的对话消息；`wrap` 选用消息类型（`Message::User`、`Message::Assistant`、
/// `Message::Tool` 等）。用例不挂会话服务，附件片段因此无从查询，这里只构造对话消息。
fn message(
    wrap: fn(ConversationMessage) -> Message,
    id: &str,
    blocks: Vec<MessageBlock>,
) -> Message {
    let mut message = wrap(ConversationMessage::new(blocks));
    message.head_mut().id = MessageId(id.to_owned());
    message
}

fn sessions() -> ServiceSessions {
    let sessions = ServiceSessions::default();
    sessions.insert(
        "s",
        ServiceSession {
            cwd: PathBuf::new(),
            created_at: 0.0,
            closed_at: None,
            ..Default::default()
        },
    );
    sessions
}

#[test]
fn message_info_puts_identity_fields_directly_in_info() {
    let user = message(
        Message::User,
        "m-1",
        vec![MessageBlock::Text { text: "hi".into() }],
    );
    let info = context_events::message_info(&user, "s", None).unwrap();
    assert_eq!(info["id"], "m-1", "{info}");
    assert_eq!(info["sessionID"], "s", "{info}");
    assert_eq!(info["role"], "user", "{info}");
    assert!(info["parentID"].is_null(), "{info}");
    assert!(
        info.get("message").is_none(),
        "content travels in message.updated: {info}"
    );

    let assistant = message(
        Message::Assistant,
        "m-2",
        vec![MessageBlock::Text {
            text: "hello".into(),
        }],
    );
    let info = context_events::message_info(&assistant, "s", Some("m-1")).unwrap();
    assert_eq!(info["role"], "assistant", "{info}");
    assert_eq!(info["parentID"], "m-1", "{info}");

    let system = message(Message::System, "m-0", vec![]);
    assert!(context_events::message_info(&system, "s", None).is_none());
}

#[test]
fn tool_results_are_reported_as_the_message_the_next_reply_answers() {
    let result = message(
        Message::Tool,
        "m-3",
        vec![MessageBlock::ToolResult {
            tool_use_id: ToolCallId::new("c-1"),
            content: "hello".into(),
            is_error: false,
        }],
    );
    let info = context_events::message_info(&result, "s", None).unwrap();
    assert_eq!(info["role"], "user", "{info}");

    let sessions = sessions();
    let user = message(Message::User, "m-1", vec![]);
    sessions.note_user_message("s", &user.head().id.0);
    sessions.note_user_message("s", &result.head().id.0);
    assert_eq!(sessions.parent_for_assistant("s").as_deref(), Some("m-3"));
}

#[test]
fn message_body_info_is_a_complete_message_that_names_its_parent() {
    let assistant = message(
        Message::Assistant,
        "m-2",
        vec![MessageBlock::Text {
            text: "hello".into(),
        }],
    );
    // SDK 契约只接受完整的消息结构：客户端靠 `sessionID` 和 `parentID` 把回复归到一轮，
    // 嵌套的 `message` 字段会让整条事件无法解码。
    let info = context_events::message_body_info(&assistant, "s", Some("m-1")).unwrap();
    assert_eq!(info["id"], "m-2", "{info}");
    assert_eq!(info["sessionID"], "s", "{info}");
    assert_eq!(info["role"], "assistant", "{info}");
    assert_eq!(info["parentID"], "m-1", "{info}");
    assert!(info.get("message").is_none(), "{info}");

    let system = message(Message::System, "m-0", vec![]);
    assert!(context_events::message_body_info(&system, "s", None).is_none());
}

#[test]
fn permission_request_gets_the_message_that_made_the_tool_call() {
    let sessions = sessions();
    let call = message(
        Message::Assistant,
        "m-2",
        vec![MessageBlock::ToolUse {
            id: ToolCallId::new("c-1"),
            name: "Bash".into(),
            input: json!({ "command": "echo hello" }),
        }],
    );
    sessions.note_tool_calls("s", &call);
    assert_eq!(
        sessions.message_for_tool_call("s", "c-1").as_deref(),
        Some("m-2")
    );
    assert_eq!(sessions.message_for_tool_call("s", "c-unknown"), None);

    use codeagent_plugin_permission::contracts::services::permission::events::PermissionRequestAskedProperties;
    let mut properties = PermissionRequestAskedProperties {
        request_id: "r-1".into(),
        tool: "Bash".into(),
        input: Default::default(),
        patterns: Vec::new(),
        always: Vec::new(),
        call_id: Some("c-1".into()),
        message_id: None,
        inheritance_tree: None,
    };
    complete_message_id(&sessions, "s", &mut properties);
    assert_eq!(properties.message_id.as_deref(), Some("m-2"));

    // 查不到调用归属时保持缺失。
    properties.call_id = Some("c-unknown".into());
    properties.message_id = None;
    complete_message_id(&sessions, "s", &mut properties);
    assert_eq!(properties.message_id, None);

    // 事件已经带有消息标识时不覆盖。
    properties.call_id = Some("c-1".into());
    properties.message_id = Some("m-9".into());
    complete_message_id(&sessions, "s", &mut properties);
    assert_eq!(properties.message_id.as_deref(), Some("m-9"));

    // 没有调用标识时无从查询。
    properties.call_id = None;
    properties.message_id = None;
    complete_message_id(&sessions, "s", &mut properties);
    assert_eq!(properties.message_id, None);
}

#[tokio::test]
async fn task_notifications_use_bound_scopes_without_sql_or_global_fallback() {
    use agent_event_journal::{EventJournal, EventView};
    use codeagent_plugin_sdk_integration::sse_event_bus::{
        EventBusOptions, SseEventBusConfig, SseEventBusPlugin,
    };
    use codeagent_plugin_task_jobs::plugin::jobs::{TaskProgress, TaskProgressProperties};
    use core_runtime_services::event_scopes::{EventScopesService, normalize_workspace};
    use std::sync::Arc;

    let runtime = cordis_rs::Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let owner = context
        .plugin(crate::service::event_scopes::EventScopesPlugin, ())
        .await
        .unwrap();
    owner.ready().await.unwrap();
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
                catalog: crate::service::public_events::catalog().unwrap(),
                output: None,
                scopes: Some(Arc::new(scopes.clone())),
                options: EventBusOptions {
                    journal: Some(journal.clone()),
                },
            },
        )
        .await
        .unwrap();
    bridge.ready().await.unwrap();
    let adapter = context
        .plugin(
            super::super::PublicEventAdaptersPlugin,
            codeagent_plugin_sdk_integration::plugin::public_events::PublicEventAdapterConfig {
                mappings: super::super::task_event_mappings(),
                runtime: None,
            },
        )
        .await
        .unwrap();
    adapter.ready().await.unwrap();
    let workspace = normalize_workspace(
        &std::env::temp_dir()
            .join("sse-merge-task")
            .to_string_lossy(),
    )
    .unwrap();
    let _session = scopes.0.bind_session("bound", &workspace, 1).unwrap();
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
        .parallel::<TaskProgress>(properties("bound"))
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
        .parallel::<TaskProgress>(properties("unbound"))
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

#[tokio::test]
async fn todo_updates_use_bound_scopes_without_sql_or_global_fallback() {
    use agent_event_journal::{EventJournal, EventView};
    use codeagent_plugin_sdk_integration::sse_event_bus::{
        EventBusOptions, SseEventBusConfig, SseEventBusPlugin,
    };
    use codeagent_plugin_tool_task_list::{
        TaskListEvent, TodoUpdated, TodoUpdatedItem, TodoUpdatedProperties,
    };
    use core_runtime_services::event_scopes::{EventScopesService, normalize_workspace};
    use std::sync::Arc;

    let runtime = cordis_rs::Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let owner = context
        .plugin(crate::service::event_scopes::EventScopesPlugin, ())
        .await
        .unwrap();
    owner.ready().await.unwrap();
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
                catalog: crate::service::public_events::catalog().unwrap(),
                output: None,
                scopes: Some(Arc::new(scopes.clone())),
                options: EventBusOptions {
                    journal: Some(journal.clone()),
                },
            },
        )
        .await
        .unwrap();
    bridge.ready().await.unwrap();
    let adapter = context
        .plugin(
            super::super::PublicEventAdaptersPlugin,
            codeagent_plugin_sdk_integration::plugin::public_events::PublicEventAdapterConfig {
                mappings: super::super::todo_event_mappings(),
                runtime: None,
            },
        )
        .await
        .unwrap();
    adapter.ready().await.unwrap();
    let workspace = normalize_workspace(
        &std::env::temp_dir()
            .join("sse-merge-todo")
            .to_string_lossy(),
    )
    .unwrap();
    let _session = scopes.0.bind_session("bound", &workspace, 1).unwrap();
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

#[tokio::test]
async fn working_directory_updates_use_the_session_scope() {
    use agent_event_journal::{EventJournal, EventView};
    use codeagent_plugin_permission::contracts::services::permission::events::{
        WorkingDirectoriesUpdated, WorkingDirectoriesUpdatedProperties, WorkingDirectoryEntry,
    };
    use codeagent_plugin_sdk_integration::sse_event_bus::{
        EventBusOptions, SseEventBusConfig, SseEventBusPlugin,
    };
    use core_runtime_services::event_scopes::{EventScopesService, normalize_workspace};
    use std::sync::Arc;
    let runtime = cordis_rs::Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let owner = context
        .plugin(crate::service::event_scopes::EventScopesPlugin, ())
        .await
        .unwrap();
    owner.ready().await.unwrap();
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
                catalog: crate::service::public_events::catalog().unwrap(),
                output: None,
                scopes: Some(Arc::new(scopes.clone())),
                options: EventBusOptions {
                    journal: Some(journal.clone()),
                },
            },
        )
        .await
        .unwrap();
    bridge.ready().await.unwrap();
    let adapter = context
        .plugin(
            super::super::PublicEventAdaptersPlugin,
            codeagent_plugin_sdk_integration::plugin::public_events::PublicEventAdapterConfig {
                mappings: super::super::permission_event_mappings(Arc::new(
                    ServiceSessions::default(),
                )),
                runtime: None,
            },
        )
        .await
        .unwrap();
    adapter.ready().await.unwrap();
    let workspace = normalize_workspace(
        &std::env::temp_dir()
            .join("sse-merge-working-directories")
            .to_string_lossy(),
    )
    .unwrap();
    let _session = scopes.0.bind_session("bound", &workspace, 1).unwrap();
    // 与其他通知事件一样，等待监听方处理完成后再读取记录。
    context
        .parallel::<WorkingDirectoriesUpdated>(WorkingDirectoriesUpdatedProperties {
            timestamp: 7,
            session_id: "bound".into(),
            directories: vec![WorkingDirectoryEntry {
                path: "/extra".into(),
                source: "session".into(),
            }],
            persist: true,
        })
        .await
        .unwrap();
    let records = journal
        .read(&EventView::workspace(workspace), 0, 64)
        .unwrap()
        .records;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].event.event_type, "working_directories.updated");
    let payload = &records[0].event.payload;
    assert_eq!(payload["sessionID"], "bound");
    assert_eq!(payload["persist"], true);
    assert_eq!(
        payload["directories"],
        json!([{"path": "/extra", "source": "session"}])
    );
    assert_eq!(payload["timestamp"], 7);
}
