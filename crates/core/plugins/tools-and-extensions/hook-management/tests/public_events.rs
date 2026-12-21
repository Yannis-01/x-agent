//! hook 两条通知事件（`session.hook_execution` / `session.hook_output`）的公开登记
//! 与统一信封落账：插件激活时经 `PublicEventMappingService` 登记映射，hook 执行后
//! 以信封事件 emit，经发布器按 `{信封编号}:{会话}` 键写入会话绑定的账本。

mod support;

use agent_event_journal::{EventJournal, EventView};
use codeagent_plugin_hook_management::callback::{CallbackHookHost, RustHookCallback};
use codeagent_plugin_plugin_framework::EventScopesPlugin;
use codeagent_plugin_sdk_integration::plugin::public_events::{
    PublicEventAdapterConfig, PublicEventAdaptersPlugin,
};
use codeagent_plugin_sdk_integration::sse_event_bus::{
    EventBusOptions, PublicEventCatalog, SseEventBusConfig, SseEventBusPlugin,
};
use cordis_plugin_sdk::Runtime;
use core_runtime_services::event_scopes::{
    EventScopesService, SessionVisibility, normalize_workspace,
};
use hook_management_contracts::services::CodeAgentHooksService;
use hook_management_contracts::*;
use serde_json::json;
use std::{sync::Arc, time::Duration};
use support::*;

fn callback_registration(event: &str, id: &str) -> HookRegistration {
    registration(definition(
        event,
        json!({"id":id,"type":"callback","callback":{"mode":"Full","callbackId":id}}),
    ))
}

fn callback_output(value: serde_json::Value) -> Arc<dyn RustHookCallback> {
    Arc::new(
        move |_: HookInvocation| -> HookFuture<'static, CallbackOutput> {
            let value = value.clone();
            Box::pin(async move { Ok(CallbackOutput::Full(value)) })
        },
    )
}

fn request_for(event: &str, session: &str) -> ExecuteCodeAgentHookRequest {
    let mut request = request(event);
    request.session_id = session.into();
    request
}

/// 挂载作用域目录、事件总线（临时账本）与公开事件适配器，再挂载 hook 插件；
/// 返回账本与作用域服务。
async fn mount_envelope_host() -> (
    Runtime,
    Arc<EventJournal>,
    EventScopesService,
    Arc<CodeAgentHooksService>,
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
    let adapters = context
        .plugin(
            PublicEventAdaptersPlugin,
            PublicEventAdapterConfig::default(),
        )
        .await
        .unwrap();
    adapters.ready().await.unwrap();
    let callbacks = Arc::new(CallbackHookHost::new(Arc::new(Host::default())));
    callbacks
        .register_callback(
            "n1".into(),
            CallbackMode::Full,
            callback_output(json!({"hookSpecificOutput":{"permissionDecision":"allow","systemMessage":"startup notice"}})),
        )
        .unwrap();
    let (_fiber, service) = mount(
        &runtime,
        callbacks,
        vec![callback_registration("SessionStart", "n1")],
    )
    .await;
    (runtime, journal, scopes, service)
}

fn workspace(tag: &str) -> String {
    normalize_workspace(
        &std::env::temp_dir()
            .join(format!("hook-envelope-path-{tag}"))
            .to_string_lossy(),
    )
    .unwrap()
}

/// 等待账本里出现 `want` 条记录；总线写入是异步的，轮询而不是立刻断言。
async fn await_records(journal: &Arc<EventJournal>, view: &EventView, want: usize) -> usize {
    let mut seen = 0;
    for _ in 0..500 {
        seen = journal.read(view, 0, 64).unwrap().records.len();
        if seen >= want {
            return seen;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    seen
}

/// 登记即声明：hook 两条事件以信封整只落账，事件名就是对外名，载荷是完整业务
/// 属性；实例级发送只进会话（工作区）视图，不进全局流。
#[tokio::test]
async fn hook_events_publish_envelopes_through_the_mapping_path() {
    let (_runtime, journal, scopes, service) = mount_envelope_host().await;
    let workspace = workspace("mapping");
    let _session = scopes
        .0
        .bind_session("session", &workspace, 1, SessionVisibility::Public)
        .unwrap();
    let view = EventView::workspace(workspace.clone());

    service
        .0
        .invoke(request_for("SessionStart", "session"))
        .await
        .unwrap();

    let seen = await_records(&journal, &view, 2).await;
    assert_eq!(seen, 2, "both hook events reach the session journal");
    let records = journal.read(&view, 0, 64).unwrap().records;
    let mut by_type: std::collections::HashMap<&str, &agent_event_journal::JournalRecord> =
        Default::default();
    for record in &records {
        by_type.insert(record.event.event_type.as_str(), record);
    }
    let execution = by_type["session.hook_execution"];
    assert_eq!(execution.event.session_id.as_deref(), Some("session"));
    assert_eq!(execution.event.payload["session_id"], "session");
    assert_eq!(execution.event.payload["hook_id"], "n1");
    assert_eq!(execution.event.payload["hook_name"], "SessionStart");
    assert_eq!(execution.event.payload["event_type"], "callback");

    let saved = execution
        .envelope
        .as_ref()
        .expect("journal stores the envelope");
    assert_eq!(saved.uuid.len(), 36);
    // uuid v7 布局：版本位是 7，变体位是 8/9/a/b。
    let uuid = saved.uuid.as_bytes();
    assert_eq!(uuid[14], b'7');
    assert!(matches!(uuid[19], b'8' | b'9' | b'a' | b'b'));
    assert!(saved.timestamp.ends_with('Z'));
    assert_eq!(saved.timestamp.len(), 24);
    assert_eq!(saved.session_id.as_deref(), Some("session"));
    assert_eq!(
        saved.source.as_deref(),
        Some("hook-management"),
        "the envelope records its publisher"
    );
    assert!(matches!(
        saved.visibility,
        core_contracts::sse_event::EnvelopeVisibility::Public
    ));

    let output = by_type["session.hook_output"];
    assert_eq!(output.event.session_id.as_deref(), Some("session"));
    assert_eq!(output.event.payload["source"], "startup");
    assert_eq!(
        output.event.payload["output"], "startup notice",
        "hook_output carries readable text, never the batch JSON"
    );
    assert_eq!(output.event.payload["succeeded"], true);
    assert_eq!(
        output.event.payload["session_id"], "session",
        "the business payload keeps its own session identity"
    );

    // 实例级（Instance）：记录挂在工作区归属上，`global_delivery` 为 false，
    // 且每个事实只落一条（没有全局流的额外副本）。
    assert_eq!(journal.position(), 2);
    assert!(records
        .iter()
        .all(|record| record.workspace.as_deref() == Some(workspace.as_str())));
    assert!(records.iter().all(|record| !record.global_delivery));
}

/// 会话未绑定：信封被发布器静默丢弃（与旧直写口径一致），不落账也不报错。
#[tokio::test]
async fn unbound_sessions_drop_the_envelope_silently() {
    let (_runtime, journal, _scopes, service) = mount_envelope_host().await;
    service
        .0
        .invoke(request_for("PreToolUse", "unbound"))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(journal.position(), 0);
}

/// 对齐 CodeAgentCLI：PreToolUse 等非 SessionStart 事件不发布 `session.hook_output`，
/// 它们的输出由 `session.hook_execution` 承担。
#[tokio::test]
async fn non_startup_events_do_not_publish_hook_output() {
    let (_runtime, journal, scopes, service) = mount_envelope_host().await;
    let workspace = workspace("non-startup");
    let _session = scopes.0.bind_session("session", &workspace, 1, SessionVisibility::Public).unwrap();
    let view = EventView::workspace(workspace.clone());

    // 挂载的注册是 SessionStart；直接用 PreToolUse 调用，批次为空且不发布 hook_output。
    // 用 SessionStart 触发后，账本应只有 execution + output 两条；再触发 PreToolUse
    // 时（没有匹配条目），账本不新增 hook_output。
    let before = journal.position();
    service
        .0
        .invoke(request_for("PreToolUse", "session"))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let records = journal.read(&view, 0, 64).unwrap().records;
    let has_output = records
        .iter()
        .any(|record| record.event.event_type == "session.hook_output");
    assert!(!has_output, "PreToolUse must not publish hook_output");
    assert_eq!(journal.position(), before, "empty batch publishes nothing");
}
/// 对齐 CodeAgentCLI：command 型 hook 的 `session.hook_execution.output` 是
/// stdout+stderr 文本拼接，不是 HookResult 的 JSON 序列化。
#[tokio::test]
async fn command_hook_execution_output_is_stdout_stderr_text() {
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
    let adapters = context
        .plugin(
            PublicEventAdaptersPlugin,
            PublicEventAdapterConfig::default(),
        )
        .await
        .unwrap();
    adapters.ready().await.unwrap();
    let host = Arc::new(Host {
        raw: HookRawOutput {
            exit_code: 0,
            stdout: r#"{"hookSpecificOutput":{"systemMessage":"hi"}}"#.into(),
            stderr: " and warned".into(),
            environment_script: None,
        },
        ..Default::default()
    });
    let (_fiber, service) = mount(
        &runtime,
        host,
        vec![registration(definition(
            "PreToolUse",
            json!({"type":"command","command":"echo hook"}),
        ))],
    )
    .await;
    let workspace = workspace("command-output");
    let _session = scopes.0.bind_session("session", &workspace, 1, SessionVisibility::Public).unwrap();
    let view = EventView::workspace(workspace.clone());

    service
        .0
        .invoke(request_for("PreToolUse", "session"))
        .await
        .unwrap();

    let seen = await_records(&journal, &view, 1).await;
    assert_eq!(seen, 1, "PreToolUse publishes only hook_execution");
    let records = journal.read(&view, 0, 64).unwrap().records;
    assert!(records
        .iter()
        .all(|record| record.event.event_type == "session.hook_execution"));
    let execution = &records[0].event;
    assert_eq!(execution.payload["event_type"], "command");
    assert_eq!(
        execution.payload["output"], r#"{"hookSpecificOutput":{"systemMessage":"hi"}} and warned"#,
        "output is stdout+stderr text concatenation"
    );
    assert_eq!(execution.payload["stdout"], r#"{"hookSpecificOutput":{"systemMessage":"hi"}}"#);
    assert_eq!(execution.payload["stderr"], " and warned");
}