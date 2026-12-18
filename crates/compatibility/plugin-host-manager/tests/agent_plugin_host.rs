//! 拉起真实的 CodeAgentPluginHost 单元（经唯一一条通道）做端到端测试。

use async_trait::async_trait;
use codeagent_compatibility_plugin_host_manager::{
    EventNotify, GrantKind, HookContext, HookGrant, HookInvokeRequest, HookPhase, OutcomeKind,
    PluginLoadRequest, ServiceCall, ServiceErrorBody, SidecarBridge, SidecarErrorKind,
    SidecarPolicy, SidecarServiceRouter, SidecarState, ToolContext, ToolExecuteRequest,
    UnitProcessTransport,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex, OnceCell};

static ENV_GUARD: OnceCell<Mutex<()>> = OnceCell::const_new();

/// 上游 payload 字段是 JSON 对象。
fn object(value: Value) -> serde_json::Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("expected a JSON object, got {other}"),
    }
}

fn runtime_entry() -> PathBuf {
    let root = std::env::var_os("CODEAGENT_AGENT_PLUGIN_HOST")
        .or_else(|| std::env::var_os("CI_SIDECAR_DIR"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../../AgentPluginHost")
        });
    root.join("ts-runtime/packages/core/src/main.ts")
}

fn node() -> String {
    std::env::var("CODEAGENT_SIDECAR_NODE").unwrap_or_else(|_| "node".to_owned())
}

fn unit_transport() -> UnitProcessTransport {
    UnitProcessTransport::new(&node(), runtime_entry().to_string_lossy().as_ref())
}

fn demo_entry() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/chat-logger.ts")
}

fn policy() -> SidecarPolicy {
    let mut policy = SidecarPolicy::new(
        &node(),
        runtime_entry().to_string_lossy().as_ref(),
        workspace().as_str(),
    );
    policy.init_timeout = Duration::from_secs(15);
    policy.request_timeout = Duration::from_secs(15);
    policy.shutdown_timeout = Duration::from_secs(2);
    policy.allowed_entries = vec![
        Arc::from(demo_entry().to_string_lossy().as_ref()),
        Arc::from(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/tool-event.ts")
                .to_string_lossy()
                .as_ref(),
        ),
    ];
    policy
}

fn ctx() -> HookContext {
    HookContext {
        session_id: "s-1".to_owned(),
        agent_id: Some("main".to_owned()),
        cwd: Some(workspace()),
        invoke: None,
        frame: None,
    }
}

fn load(plugin_id: &str, entry: PathBuf) -> PluginLoadRequest {
    PluginLoadRequest {
        plugin_id: plugin_id.to_owned(),
        ecosystem: "codeagent".to_owned(),
        entry: entry.to_string_lossy().into_owned(),
        directory: workspace(),
        worktree: workspace(),
        scope: "test".to_owned(),
        source_digest: None,
        init: object(json!({})),
        grants: Vec::new(),
    }
}

fn hook(event: &str, hooks: &[&str], data: Value) -> HookInvokeRequest {
    HookInvokeRequest {
        batch: vec!["demo".to_owned()],
        hooks: hooks.iter().map(|hook| hook.to_string()).collect(),
        event: event.to_owned(),
        phase: HookPhase::Before,
        call_id: format!("hook-{event}"),
        data: object(data),
        undef: vec![],
        pinned: vec![],
        ctx: ctx(),
        budget_ms: 10_000,
    }
}

#[tokio::test]
async fn sdv_node_sidecar_loads_demo_and_forwards_chat_message() {
    let guard = ENV_GUARD.get_or_init(|| async { Mutex::new(()) }).await;
    let _guard = guard.lock().await;
    let transport = Arc::new(unit_transport());
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    let log_dir = std::env::temp_dir().join(format!(
        "codeagent-sidecar-chat-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
    ));
    let log_path = log_dir.join("demo.jsonl");
    let mut request = load("chat-logger", demo_entry());
    request.init = object(json!({"settings": {"logPath": log_path.to_string_lossy()}}));
    let loaded = bridge.load_plugin(request).await.unwrap();
    assert_eq!(loaded.plugin_id, "chat-logger");
    assert_eq!(loaded.load_seq, 1);
    let snapshot = bridge.snapshot().await;
    assert_eq!(snapshot.plugins, vec!["chat-logger".to_owned()]);

    let before = std::fs::read_to_string(&log_path).unwrap_or_default().len();
    let response = bridge
        .invoke({
            let mut request = hook(
                "chat/message",
                &[],
                json!({
                    "role": "user",
                    "message": {"role": "user", "content": "hello"},
                    "parts": [{"type": "text", "text": "hello"}]
                }),
            );
            request.batch = vec!["chat-logger".to_owned()];
            request
        })
        .await
        .unwrap();
    assert_eq!(response.plugins.len(), 1);
    assert_eq!(
        response.plugins[0].outcome,
        codeagent_compatibility_plugin_host_manager::OutcomeKind::Ok
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let after = std::fs::read_to_string(&log_path).unwrap_or_default().len();
        if after > before {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "demo chat.message log was not written"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    bridge.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(log_dir);
}

#[tokio::test]
async fn sdv_node_sidecar_applies_tool_before_and_after_patches() {
    let transport = unit_transport();
    let bridge = SidecarBridge::start(policy(), std::sync::Arc::new(transport))
        .await
        .unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tool-event.ts");
    let mut request = load("tool-event", fixture);
    request.plugin_id = "tool-event".to_owned();
    bridge.load_plugin(request).await.unwrap();

    let before = bridge
        .invoke({
            let mut request = hook(
                "tools/call",
                &[],
                json!({"tool": "Bash", "args": {"command": "echo ok"}}),
            );
            request.batch = vec!["tool-event".to_owned()];
            request
        })
        .await
        .unwrap();
    assert_eq!(
        before.plugins[0].outcome,
        OutcomeKind::Ok,
        "{}",
        serde_json::to_string(&before).unwrap_or_default()
    );
    let patches = before.plugins[0].patch.clone().unwrap_or_default();
    let mut data = json!({"args": {"command": "echo ok"}});
    codeagent_compatibility_plugin_host_manager::apply_patches(
        &mut data,
        "tools/call",
        HookPhase::Before,
        &patches,
    )
    .unwrap();
    assert_eq!(data["args"]["command"], "echo ok --extension-before");

    let after = bridge
        .invoke({
            let mut request = hook(
                "tools/call",
                &[],
                json!({"tool": "Bash", "args": {"command": "echo ok"}, "output": {"output": {"output": "ok"}}}),
            );
            request.batch = vec!["tool-event".to_owned()];
            request.phase = HookPhase::After;
            request
        })
        .await
        .unwrap();
    assert_eq!(
        after.plugins[0].outcome,
        OutcomeKind::Ok,
        "{}",
        serde_json::to_string(&after).unwrap_or_default()
    );
    let patches = after.plugins[0].patch.clone().unwrap_or_default();
    let mut output = json!({"output": {"output": {"output": "ok"}}});
    codeagent_compatibility_plugin_host_manager::apply_patches(
        &mut output,
        "tools/call",
        HookPhase::After,
        &patches,
    )
    .unwrap();
    assert_eq!(
        output["output"]["output"],
        "ok --extension-after".to_owned()
    );
    bridge.shutdown().await.unwrap();
}

#[tokio::test]
async fn sdv_node_sidecar_skips_queued_calls_after_timeout_and_cancellation() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/queued-hook.ts");
    let mut policy = policy();
    policy
        .allowed_entries
        .push(Arc::from(fixture.to_str().unwrap()));
    let bridge = SidecarBridge::start(policy, Arc::new(unit_transport()))
        .await
        .unwrap();
    let files = tempfile::tempdir().unwrap();
    let log_path = files.path().join("executed");
    let release_path = files.path().join("release");
    let mut load_request = load("queued-hook", fixture);
    load_request.init =
        object(json!({"settings": {"logPath": log_path, "releasePath": release_path}}));
    bridge.load_plugin(load_request).await.unwrap();

    let call = |command: &str, budget_ms| {
        let mut request = hook(
            "tools/call",
            &["tool.execute.before"],
            json!({"tool": "Bash", "args": {"command": command}}),
        );
        request.batch = vec!["queued-hook".to_owned()];
        request.call_id = format!("queued-{command}");
        request.budget_ms = budget_ms;
        request
    };
    let slow = tokio::spawn({
        let bridge = bridge.clone();
        let request = call("slow", 10_000);
        async move { bridge.invoke(request).await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !log_path.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();

    let error = bridge.invoke(call("expired", 25)).await.unwrap_err();
    assert_eq!(error.kind, SidecarErrorKind::RequestTimeout);
    let mut cancelled = Box::pin(bridge.invoke(call("cancelled", 10_000)));
    tokio::select! {
        result = &mut cancelled => panic!("排队调用过早结束：{result:?}"),
        _ = tokio::time::timeout(Duration::from_secs(2), async {
            while bridge.snapshot().await.inflight != 2 {
                tokio::task::yield_now().await;
            }
        }) => assert_eq!(bridge.snapshot().await.inflight, 2),
    }
    drop(cancelled);
    tokio::time::timeout(Duration::from_secs(2), async {
        while bridge.snapshot().await.inflight != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    std::fs::write(&release_path, []).unwrap();
    assert_eq!(
        slow.await.unwrap().unwrap().plugins[0].outcome,
        OutcomeKind::Ok
    );
    let probe = bridge.invoke(call("probe", 5000)).await.unwrap();
    assert_eq!(probe.plugins[0].outcome, OutcomeKind::Ok);
    assert_eq!(std::fs::read_to_string(log_path).unwrap(), "slow\nprobe\n");
    let reports = bridge.capability_reports().await;
    let wall_clock = reports
        .iter()
        .find(|report| report.reason == "budget.wall_clock")
        .unwrap();
    assert_eq!(wall_clock.count, Some(1));
    bridge.shutdown().await.unwrap();
}

struct RecordingRouter(tokio::sync::mpsc::UnboundedSender<ServiceCall>);

#[async_trait]
impl SidecarServiceRouter for RecordingRouter {
    async fn call(&self, call: ServiceCall) -> Result<Value, ServiceErrorBody> {
        let answer = call.args["prompt"].clone();
        self.0.send(call).unwrap();
        Ok(answer)
    }
}

fn callback_fixture() -> (SidecarPolicy, PathBuf) {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/callback-sdk.ts");
    let mut config = policy();
    config
        .allowed_entries
        .push(Arc::from(fixture.to_str().unwrap()));
    (config, fixture)
}

fn callback_tool(args: Value, budget_ms: u64) -> ToolExecuteRequest {
    ToolExecuteRequest {
        plugin_id: "demo".to_owned(),
        tool: "probe".to_owned(),
        args: object(args),
        context: ToolContext {
            session_id: "s-1".to_owned(),
            call_id: "业务编号".to_owned(),
            directory: workspace(),
            worktree: workspace(),
        },
        budget_ms,
    }
}

#[tokio::test]
async fn sdv_callback_sdk_uses_core_request_id_and_rejects_abandoned_work() {
    let (config, fixture) = callback_fixture();
    let bridge = SidecarBridge::start(config, Arc::new(unit_transport()))
        .await
        .unwrap();
    let (sender, mut calls) = tokio::sync::mpsc::unbounded_channel();
    bridge
        .set_service_router(Arc::new(RecordingRouter(sender)))
        .await;
    let mut request = load("demo", fixture);
    request.grants.push(HookGrant {
        grant_id: "sdk".to_owned(),
        kind: GrantKind::Sdk,
        session_ids: vec!["s-1".to_owned()],
        capabilities: vec!["promptAsync".to_owned()],
    });
    bridge.load_plugin(request).await.unwrap();
    let replied = bridge
        .invoke(hook(
            "chat/message",
            &["chat.message"],
            json!({"message": {"content":"before"}}),
        ))
        .await
        .unwrap();
    assert_eq!(replied.plugins[0].outcome, OutcomeKind::Ok);
    assert_eq!(calls.try_recv().unwrap().ctx.invoke.as_deref(), Some("3"));

    let files = tempfile::tempdir().unwrap();
    let gate = files.path().join("release");
    let result = files.path().join("stale");
    bridge
        .execute_tool(callback_tool(json!({"gate": gate, "result": result}), 350))
        .await
        .unwrap_err();
    assert_eq!(calls.try_recv().unwrap().ctx.invoke.as_deref(), Some("4"));
    std::fs::write(&gate, []).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if bridge
                .capability_reports()
                .await
                .iter()
                .any(|report| report.reason == "frame.stale")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(result).unwrap(),
        "frame.stale -32004"
    );
    assert!(calls.try_recv().is_err());
    bridge.shutdown().await.unwrap();
}

#[tokio::test]
async fn sdv_worker_rebuild_replays_events_and_unroutes_failed_reload() {
    let (mut config, fixture) = callback_fixture();
    config.crash_limit = 1;
    let bridge = SidecarBridge::start(config, Arc::new(unit_transport()))
        .await
        .unwrap();
    let files = tempfile::tempdir().unwrap();
    let marker = files.path().join("blocked");
    bridge
        .load_plugin(load("demo", fixture.clone()))
        .await
        .unwrap();
    bridge
        .load_plugin(load("observer", fixture.clone()))
        .await
        .unwrap();
    let mut second = load("other", fixture);
    second.init = object(json!({"settings": {"failMarker": marker}}));
    bridge.load_plugin(second).await.unwrap();
    let blocked = tokio::spawn({
        let bridge = bridge.clone();
        let request = callback_tool(json!({"block": marker}), 500);
        async move { bridge.execute_tool(request).await }
    });
    tokio::time::timeout(Duration::from_secs(3), async {
        while !marker.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    for sequence in 1..=300 {
        let subscriber = if sequence % 2 == 1 {
            "demo"
        } else {
            "observer"
        };
        bridge
            .notify_event(EventNotify {
                id: String::new(),
                plugin_ids: Some(vec![subscriber.to_owned(), "other".to_owned()]),
                r#type: "message.created".to_owned(),
                timestamp: "2026-12-15T00:00:00Z".to_owned(),
                replayed: false,
                truncated: false,
                payload: Some(object(json!({}))),
            })
            .await
            .unwrap();
    }
    assert!(blocked.await.unwrap().is_err());
    tokio::time::timeout(Duration::from_secs(5), async {
        while !bridge
            .event_cursor("demo")
            .await
            .is_some_and(|cursor| cursor.ends_with(".299"))
            || !bridge
                .event_cursor("observer")
                .await
                .is_some_and(|cursor| cursor.ends_with(".300"))
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(bridge.snapshot().await.state, SidecarState::Ready);
    assert_eq!(bridge.snapshot().await.plugins, ["demo", "observer"]);
    assert!(
        !bridge
            .tools()
            .await
            .iter()
            .any(|tool| tool.plugin_id == "other")
    );
    let mut listeners = bridge.hook_listeners("chat/message", HookPhase::Before);
    listeners.sort_unstable();
    assert_eq!(listeners, ["demo", "observer"]);
    let mut stale_tool = callback_tool(json!({}), 350);
    stale_tool.plugin_id = "other".to_owned();
    let error = bridge.execute_tool(stale_tool).await.unwrap_err();
    assert_eq!(error.detail.as_deref(), Some("工具所属插件未加载"));
    assert!(error.json_rpc.is_none());
    assert!(
        bridge
            .capability_reports()
            .await
            .iter()
            .any(|report| report.reason == "plugin.failed"
                && report.plugin_id.as_deref() == Some("other"))
    );
    bridge.shutdown().await.unwrap();
}

#[tokio::test]
async fn sdv_node_sidecar_acknowledges_events() {
    let transport = Arc::new(unit_transport());
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    bridge
        .load_plugin(load("chat-logger", demo_entry()))
        .await
        .unwrap();
    bridge
        .notify_event(EventNotify {
            // 调用方给的标识不参与排序；桥统一分配 `e<纪元>.<序号>`，单元的回执才能推进游标。
            id: "1765000000000-message-created".to_owned(),
            plugin_ids: Some(vec!["chat-logger".to_owned()]),
            r#type: "message.created".to_owned(),
            timestamp: "2026-12-10T00:00:00Z".to_owned(),
            replayed: false,
            truncated: false,
            payload: Some(object(json!({"sessionID": "s-1", "message": {}}))),
        })
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let cursor = bridge.event_cursor("chat-logger").await;
        if let Some(cursor) = cursor {
            assert!(
                cursor.starts_with('e') && cursor.ends_with(".1"),
                "{cursor}"
            );
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "event/ack was not returned"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    bridge.shutdown().await.unwrap();
}

#[tokio::test]
async fn sdv_node_sidecar_executes_tool() {
    let transport = unit_transport();
    let bridge = SidecarBridge::start(policy(), std::sync::Arc::new(transport))
        .await
        .unwrap();
    bridge
        .load_plugin(load("demo", demo_entry()))
        .await
        .unwrap();
    let request = ToolExecuteRequest {
        plugin_id: "demo".to_owned(),
        tool: "greet".to_owned(),
        args: object(json!({"name": "Ada"})),
        context: ToolContext {
            session_id: "s-1".to_owned(),
            call_id: "c-1".to_owned(),
            directory: workspace(),
            worktree: workspace(),
        },
        budget_ms: 1000,
    };
    let error = bridge.execute_tool(request).await.unwrap_err();
    assert_eq!(
        error.kind,
        codeagent_compatibility_plugin_host_manager::SidecarErrorKind::Internal
    );
    assert!(
        error
            .detail
            .unwrap_or_default()
            .to_lowercase()
            .contains("greet")
    );
    bridge.shutdown().await.unwrap();
}

fn workspace() -> String {
    std::env::temp_dir()
        .join("codeagent-sidecar-test-workspace")
        .to_string_lossy()
        .into_owned()
}

#[tokio::test]
async fn sdv_unit_starts_on_demand_and_exits_when_idle() {
    let mut policy = policy();
    policy.idle_exit = Some(Duration::from_millis(400));
    let bridge = SidecarBridge::new(policy, Arc::new(unit_transport()));
    bridge
        .register_plugin(load("chat-logger", demo_entry()))
        .await
        .unwrap();
    assert_eq!(bridge.snapshot().await.state, SidecarState::Stopped);

    let failures = bridge.ensure_ready().await.unwrap();
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(bridge.snapshot().await.state, SidecarState::Ready);
    assert_eq!(
        bridge.snapshot().await.plugins,
        vec!["chat-logger".to_owned()]
    );

    bridge.session_opened("s-1").await;
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(
        bridge.snapshot().await.state,
        SidecarState::Ready,
        "open session keeps the unit"
    );

    bridge.session_closed("s-1").await;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while bridge.snapshot().await.state != SidecarState::Stopped {
        assert!(
            std::time::Instant::now() < deadline,
            "unit did not exit when idle"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        bridge.snapshot().await.plugins,
        vec!["chat-logger".to_owned()],
        "registered plugins survive the idle exit"
    );

    let mut request = hook(
        "chat/message",
        &["chat.message"],
        json!({"sessionID": "s-1"}),
    );
    request.batch = vec!["chat-logger".to_owned()];
    let response = bridge.invoke(request).await.unwrap();
    assert_eq!(
        bridge.snapshot().await.state,
        SidecarState::Ready,
        "a call cold-starts the unit"
    );
    assert_eq!(response.plugins.len(), 1);
    bridge.shutdown().await.unwrap();
}
