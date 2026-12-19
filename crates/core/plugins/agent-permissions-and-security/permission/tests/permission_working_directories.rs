//! 额外工作目录的变化事件：通过已挂载的权限插件添加和删除目录，核对 `working_directories.updated` 的内容。
//!
//! 事件在目录列表确实发生变化后发出并带统一外层：会话归属在外层的 `session_id` 上，属性是
//! 更新后的完整列表和这次变更是否持久化；操作失败或只是查询时不发事件。

use codeagent_plugin_permission::contracts::permission::{
    AddAdditionalDirectory, ManageAdditionalDirectories, RemoveAdditionalDirectory,
};
use codeagent_plugin_permission::contracts::services::permission::AdditionalDirectoriesService;
use codeagent_plugin_permission::contracts::services::permission::events::EventEnvelope;
use codeagent_plugin_permission::contracts::services::permission::events::WorkingDirectoriesUpdated;
use codeagent_plugin_permission::contracts::services::permission::events::WorkingDirectoriesUpdatedProperties;
use cordis_plugin_sdk::Runtime;
use serde_json::json;
use std::sync::{Arc, Mutex};

/// 把事件记录下来的监听器。
type Log = Arc<Mutex<Vec<EventEnvelope<WorkingDirectoriesUpdatedProperties>>>>;

fn log() -> (
    Log,
    Arc<dyn Fn(EventEnvelope<WorkingDirectoriesUpdatedProperties>) + Send + Sync>,
) {
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let sink = log.clone();
    (
        log.clone(),
        Arc::new(move |payload| sink.lock().unwrap().push(payload)),
    )
}

/// 一个位于系统临时目录下、已经创建好的绝对路径。
fn absolute(name: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("codex-working-directories-{name}"));
    std::fs::create_dir_all(&path).unwrap();
    path
}

/// 取出已记录的事件。
fn take(log: &Log) -> Vec<EventEnvelope<WorkingDirectoriesUpdatedProperties>> {
    std::mem::take(&mut log.lock().unwrap())
}

/// 挂载一个把事件内容记录下来的监听插件。
async fn listen(
    root: &cordis_plugin_sdk::Context,
    sink: Arc<dyn Fn(EventEnvelope<WorkingDirectoriesUpdatedProperties>) + Send + Sync>,
) {
    use cordis_plugin_sdk::{
        Listener, ListenerOptions, PluginRunContext, PreparedPlugin, sdk::FunctionPlugin,
    };
    root.spawn(
        PreparedPlugin::prepare(
            FunctionPlugin::new(
                "log-working-directories",
                move |ctx: PluginRunContext, _: Arc<()>| {
                    let sink = sink.clone();
                    async move {
                        ctx.on::<WorkingDirectoriesUpdated>(
                            Listener::observer_sync(move |_, payload| {
                                sink(payload);
                                Ok(())
                            })
                            .options(ListenerOptions::global()),
                        )
                        .unwrap();
                        Ok::<_, std::io::Error>(())
                    }
                },
            ),
            (),
        )
        .unwrap(),
    )
    .await
    .unwrap();
}

/// 通过插件的服务添加或删除一个目录，返回更新后的列表。
async fn change(
    root: &cordis_plugin_sdk::Context,
    add: bool,
    path: &std::path::Path,
    persist: bool,
) -> Result<
    Vec<codeagent_plugin_permission::contracts::permission::AdditionalDirectory>,
    codeagent_plugin_permission::contracts::permission::PermissionError,
> {
    let service = root.get::<AdditionalDirectoriesService>().unwrap();
    let path = path.to_path_buf();
    service
        .call_async(move |service, _| async move {
            if add {
                service
                    .add_additional_directory(AddAdditionalDirectory {
                        session_id: "s".into(),
                        path,
                        persist,
                        directory: None,
                    })
                    .await
            } else {
                service
                    .remove_additional_directory(RemoveAdditionalDirectory {
                        session_id: "s".into(),
                        path,
                        persist,
                        directory: None,
                    })
                    .await
            }
        })
        .await
        .unwrap()
}

fn directories(event: &WorkingDirectoriesUpdatedProperties) -> Vec<(String, String)> {
    event
        .directories
        .iter()
        .map(|entry| (entry.path.clone(), entry.source.clone()))
        .collect()
}

/// 事件属性只包含业务字段：目录列表和持久化标记；会话归属只出现在外层。
fn has_only_business_properties(
    event: &EventEnvelope<WorkingDirectoriesUpdatedProperties>,
) -> bool {
    serde_json::to_value(&event.properties)
        .ok()
        .and_then(|value| value.as_object().cloned())
        .is_some_and(|properties| {
            properties.len() == 2
                && properties.contains_key("directories")
                && properties.contains_key("persist")
        })
}

/// SDV for the working_directories.updated event.
/// # Brief
/// Adding a session directory emits an envelope with the session id, the full list and the persist
/// flag; removing it emits the empty list; a failed removal and a plain listing emit nothing.
#[tokio::test]
async fn sdv_working_directories_updated_event() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (log, sink) = log();
    listen(&root, sink).await;
    let permission = root
        .spawn(
            cordis_plugin_sdk::PreparedPlugin::prepare(
                codeagent_plugin_permission::PermissionEvaluatePlugin,
                codeagent_plugin_permission::PermissionConfig::default(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let directory = absolute("event");

    let added = change(&root, true, &directory, false).await.unwrap();
    let events = take(&log);
    assert_eq!(events.len(), 1, "one event per successful change");
    assert_eq!(events[0].session_id.as_deref(), Some("s"));
    assert_eq!(events[0].r#type, "working_directories.updated");
    assert_eq!(events[0].source.as_deref(), Some("permission"));
    assert_eq!(events[0].properties.persist, false);
    assert!(
        has_only_business_properties(&events[0]),
        "properties carry only business fields"
    );
    assert_eq!(
        directories(&events[0].properties),
        vec![(
            added[0].path.to_string_lossy().into_owned(),
            "session".to_owned()
        )],
        "the event carries the full updated list"
    );

    // 只查询时不发事件。
    let service = root.get::<AdditionalDirectoriesService>().unwrap();
    service
        .call_async(
            |service, _| async move { service.list_additional_directories("s", None).await },
        )
        .await
        .unwrap()
        .unwrap();
    assert!(take(&log).is_empty(), "listing emits nothing");

    // 删除不存在的目录会失败，不发事件。
    let other = absolute("other");
    assert!(change(&root, false, &other, false).await.is_err());
    assert!(take(&log).is_empty(), "a failed change emits nothing");

    // 添加不存在的目录同样失败，不发事件。
    let missing = std::env::temp_dir().join("codex-working-directories-missing");
    let _ = std::fs::remove_dir_all(&missing);
    assert!(change(&root, true, &missing, false).await.is_err());
    assert!(take(&log).is_empty(), "a rejected add emits nothing");

    change(&root, false, &directory, false).await.unwrap();
    let events = take(&log);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].session_id.as_deref(), Some("s"));
    assert_eq!(events[0].properties.persist, false);
    assert!(
        events[0].properties.directories.is_empty(),
        "removal reports the empty list"
    );
    assert_eq!(
        json!(events[0].properties),
        json!({
            "directories": [],
            "persist": false,
        })
    );
    permission.dispose().await.unwrap();
}

/// SDV for the persist flag and for failed persisted changes.
/// # Brief
/// A change that carries the persist flag reports `persist: true`; a persisted add fails without a
/// settings writer and emits nothing.
#[tokio::test]
async fn sdv_working_directories_updated_reports_persist_and_skips_failed_changes() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (log, sink) = log();
    listen(&root, sink).await;
    let permission = root
        .spawn(
            cordis_plugin_sdk::PreparedPlugin::prepare(
                codeagent_plugin_permission::PermissionEvaluatePlugin,
                codeagent_plugin_permission::PermissionConfig::default(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let directory = absolute("event");

    // 没有挂载配置模块时不能把目录写入配置：操作失败，不发事件。
    assert!(change(&root, true, &directory, true).await.is_err());
    assert!(
        take(&log).is_empty(),
        "a failed persisted change emits nothing"
    );

    // 会话级目录带持久化标记删除时只作用于该会话，操作成功，事件如实报告这个标记。
    change(&root, true, &directory, false).await.unwrap();
    assert_eq!(take(&log).len(), 1);
    let removed = change(&root, false, &directory, true).await.unwrap();
    assert!(removed.is_empty());
    let events = take(&log);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].session_id.as_deref(), Some("s"));
    assert_eq!(events[0].properties.persist, true);
    assert!(events[0].properties.directories.is_empty());
    permission.dispose().await.unwrap();
}
