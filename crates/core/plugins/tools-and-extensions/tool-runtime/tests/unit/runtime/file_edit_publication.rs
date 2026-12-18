//! 文件变更公开发布的验证：同一次变更发两个视角的公开事件，各自独立标识。
//!
//! 归属解析和落盘由总线接收侧完成；缺少会话时如实跳过。

use super::*;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cordis_plugin_sdk::{InjectSpec, Listener, Runtime};
use core_contracts::CallContext;
use std::sync::{Arc, Mutex};
use tool_execution_contracts::ToolFileEdit;

/// 监听器记录的文件变更事实。
#[derive(Clone, Debug, PartialEq)]
struct SeenEdit {
    uuid: String,
    visibility: ev::EventVisibility,
    session: Option<String>,
    payload: ev::ToolCallFileEdit,
}

fn addressed_request() -> CallContext {
    let mut request = CallContext::new(
        "run-1".into(),
        "run-1".into(),
        std::time::Instant::now() + std::time::Duration::from_secs(5),
        "subject".into(),
    );
    request.session_id = Some("session".into());
    request
}

fn runtime() -> Runtime {
    Runtime::new(tokio::runtime::Handle::current())
}

/// 在注入的插件上下文上登记两个视角的监听，返回用于发布的根上下文和记录。
async fn host_file_listeners(
    runtime: &Runtime,
) -> (
    cordis_plugin_sdk::Context,
    Arc<Mutex<Vec<SeenEdit>>>,
    Arc<Mutex<Vec<SeenEdit>>>,
) {
    let edited: Arc<Mutex<Vec<SeenEdit>>> = Arc::default();
    let watcher: Arc<Mutex<Vec<SeenEdit>>> = Arc::default();
    let context = runtime.context();
    let edited_sink = edited.clone();
    let watcher_sink = watcher.clone();
    let owner = context
        .inject(
            "test.file-edit-publication",
            InjectSpec::none(),
            move |ctx| {
                let edited_sink = edited_sink.clone();
                let watcher_sink = watcher_sink.clone();
                async move {
                    ctx.on(Listener::<ev::ToolCallFileEditedEvent>::observer_sync(
                        move |_, event| {
                            edited_sink.lock().unwrap().push(SeenEdit {
                                uuid: event.uuid.clone(),
                                visibility: event.visibility,
                                session: event.session_id.clone(),
                                payload: event.properties.clone(),
                            });
                            Ok(())
                        },
                    ))
                    .unwrap();
                    ctx.on(
                        Listener::<ev::ToolCallFileWatcherUpdatedEvent>::observer_sync(
                            move |_, event| {
                                watcher_sink.lock().unwrap().push(SeenEdit {
                                    uuid: event.uuid.clone(),
                                    visibility: event.visibility,
                                    session: event.session_id.clone(),
                                    payload: event.properties.clone(),
                                });
                                Ok(())
                            },
                        ),
                    )
                    .unwrap();
                    Ok::<(), std::io::Error>(())
                }
            },
        )
        .await
        .unwrap();
    owner.ready().await.unwrap();
    (context, edited, watcher)
}

#[tokio::test]
async fn one_edit_publishes_both_perspectives_with_distinct_ids() {
    let runtime = runtime();
    let (context, edited, watcher) = host_file_listeners(&runtime).await;
    let request = addressed_request();
    let created = ToolFileEdit::Created {
        path: "/tmp/a.txt".into(),
    };
    assert_eq!(
        publish_file_edit(&context, &request, "call-1", "write_file", &created),
        2
    );

    let edited = edited.lock().unwrap().clone();
    let watcher = watcher.lock().unwrap().clone();
    assert_eq!(edited.len(), 1);
    assert_eq!(watcher.len(), 1);
    // 两个视角各带独立标识，其余字段一致。
    assert_ne!(edited[0].uuid, watcher[0].uuid);
    assert_eq!(edited[0].visibility, ev::EventVisibility::Public);
    assert_eq!(edited[0].session.as_deref(), Some("session"));
    assert_eq!(edited[0].payload, watcher[0].payload);
    assert_eq!(edited[0].payload.session_id.as_str(), "session");
    assert_eq!(edited[0].payload.call_id, "call-1");
    assert_eq!(edited[0].payload.tool_name, "write_file");
    assert_eq!(edited[0].payload.path, "/tmp/a.txt");
    assert_eq!(edited[0].payload.operation, ev::FileEditOperation::Add);
}

#[tokio::test]
async fn a_changed_file_reports_the_change_operation() {
    let runtime = runtime();
    let (context, edited, _) = host_file_listeners(&runtime).await;
    let request = addressed_request();
    let changed = ToolFileEdit::Changed {
        path: "/tmp/b.txt".into(),
    };
    assert_eq!(
        publish_file_edit(&context, &request, "call-2", "edit_file", &changed),
        2
    );
    let edited = edited.lock().unwrap().clone();
    assert_eq!(edited[0].payload.operation, ev::FileEditOperation::Change);
}

#[tokio::test]
async fn an_edit_without_session_is_skipped() {
    let runtime = runtime();
    let context = runtime.context();
    let mut request = addressed_request();
    request.session_id = None;
    let created = ToolFileEdit::Created {
        path: "/tmp/a.txt".into(),
    };
    assert_eq!(
        publish_file_edit(&context, &request, "call-1", "write_file", &created),
        0
    );
}
