//! Contract tests for the injectable sidecar runtime bridge.

use async_trait::async_trait;
use codeagent_compatibility_plugin_host_manager::{
    AbortScope, EventNotify, HookContext, HookGrant, HookInvokeRequest, HookPatch, HookPhase,
    PatchOp, PluginLoadRequest, ServiceCall, ServiceErrorBody, ServiceResult, SidecarBridge,
    SidecarErrorKind, SidecarPolicy, SidecarServiceRouter, SidecarTransport,
};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

type FrameHandler = Box<dyn Fn(&str) -> Vec<String> + Send + Sync>;

struct MockTransport {
    incoming: AsyncMutex<UnboundedReceiver<String>>,
    incoming_tx: UnboundedSender<String>,
    sent: AsyncMutex<Vec<String>>,
    handler: FrameHandler,
    fail_connect: AsyncMutex<bool>,
    closed: AtomicBool,
}

impl MockTransport {
    fn new(handler: FrameHandler) -> Arc<Self> {
        let (sender, receiver) = unbounded_channel();
        Arc::new(Self {
            incoming: AsyncMutex::new(receiver),
            incoming_tx: sender,
            sent: AsyncMutex::new(Vec::new()),
            handler,
            fail_connect: AsyncMutex::new(false),
            closed: AtomicBool::new(false),
        })
    }

    async fn close_incoming(&self) {
        self.closed.store(true, Ordering::Release);
        let _ = self.incoming_tx.send("__closed__".to_owned());
    }

    async fn sent(&self) -> Vec<String> {
        self.sent.lock().await.clone()
    }

    async fn queue(&self, line: impl Into<String>) {
        self.incoming_tx.send(line.into()).expect("queue receiver");
    }
}

#[async_trait]
impl SidecarTransport for MockTransport {
    async fn connect(
        &self,
    ) -> Result<(), codeagent_compatibility_plugin_host_manager::SidecarError> {
        if *self.fail_connect.lock().await {
            return Err(codeagent_compatibility_plugin_host_manager::SidecarError::kind(
                codeagent_compatibility_plugin_host_manager::SidecarErrorKind::TransportUnavailable,
            ));
        }
        self.closed.store(false, Ordering::Release);
        Ok(())
    }

    async fn send(
        &self,
        frame: &str,
    ) -> Result<(), codeagent_compatibility_plugin_host_manager::SidecarError> {
        self.sent.lock().await.push(frame.to_owned());
        for response in (self.handler)(frame) {
            self.incoming_tx.send(response).expect("queue receiver");
        }
        Ok(())
    }

    async fn recv(
        &self,
    ) -> Result<Option<String>, codeagent_compatibility_plugin_host_manager::SidecarError> {
        if self.closed.load(Ordering::Acquire) {
            return Ok(None);
        }
        let line = self.incoming.lock().await.recv().await;
        if self.closed.load(Ordering::Acquire) || line.as_deref() == Some("__closed__") {
            return Ok(None);
        }
        Ok(line)
    }

    async fn shutdown(
        &self,
    ) -> Result<(), codeagent_compatibility_plugin_host_manager::SidecarError> {
        Ok(())
    }
}

/// 上游 payload 字段是 JSON 对象。
fn object(value: Value) -> serde_json::Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("expected a JSON object, got {other}"),
    }
}

fn policy() -> SidecarPolicy {
    let mut policy = SidecarPolicy::new("node", "test-sidecar.mjs", "test-workspace");
    policy.init_timeout = Duration::from_secs(1);
    policy.request_timeout = Duration::from_millis(80);
    policy.shutdown_timeout = Duration::from_millis(80);
    policy.restart_attempts = 2;
    policy.restart_backoff = Duration::from_millis(1);
    policy.allowed_entries = vec![Arc::from("test-repo/demo.ts")];
    policy
}

/// 契约登记的全部方法：单元握手时据此声明自己实现了哪些方法。
fn all_methods() -> Vec<&'static str> {
    external_wire::boundary::METHODS
        .iter()
        .map(|spec| spec.name)
        .collect()
}

fn initialize_response(id: u64) -> String {
    initialize_with(
        id,
        json!(all_methods()),
        external_wire::boundary::PROTOCOL_VERSION,
    )
}

fn initialize_with(id: u64, methods: Value, version: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "protocolVersion": version,
            "adapters": [],
            "methods": methods,
            "isolation": {"envFiltered": true, "channel": "application-port"}
        }
    })
    .to_string()
}

/// 在 `inner` 之外，对每条 `event/notify` 按目标插件回 `event/ack`。
fn acking(inner: FrameHandler) -> FrameHandler {
    Box::new(move |line: &str| {
        let frame: Value = serde_json::from_str(line).expect("test transport frame");
        if frame["method"] != "event/notify" {
            return inner(line);
        }
        let targets = frame["params"]["pluginIds"]
            .as_array()
            .cloned()
            .unwrap_or_else(|| vec![json!("demo")]);
        targets
            .into_iter()
            .map(|plugin_id| {
                json!({
                    "jsonrpc": "2.0",
                    "method": "event/ack",
                    "params": {"pluginId": plugin_id, "cursor": frame["params"]["id"]}
                })
                .to_string()
            })
            .collect()
    })
}

fn sent_with(sent: &[String], method: &str) -> Vec<Value> {
    sent.iter()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|frame| frame["method"] == method)
        .collect()
}

fn created_event() -> EventNotify {
    EventNotify {
        id: String::new(),
        plugin_ids: None,
        r#type: "message.created".to_owned(),
        timestamp: "2026-12-09T10:00:00Z".to_owned(),
        replayed: false,
        truncated: false,
        payload: Some(object(json!({"sessionID": "s-1"}))),
    }
}

async fn wait_for_state(
    bridge: &SidecarBridge,
    state: codeagent_compatibility_plugin_host_manager::SidecarState,
) {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while bridge.snapshot().await.state != state {
        assert!(
            std::time::Instant::now() < deadline,
            "bridge did not reach {state:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn load_request() -> PluginLoadRequest {
    PluginLoadRequest {
        plugin_id: "demo".to_owned(),
        ecosystem: "codeagent".to_owned(),
        entry: "test-repo/demo.ts".into(),
        directory: "test-repo".into(),
        worktree: "test-repo".into(),
        scope: "global".to_owned(),
        source_digest: Some("sha256:demo".to_owned()),
        init: object(json!({})),
        grants: vec![HookGrant {
            grant_id: "g-1".to_owned(),
            kind: codeagent_compatibility_plugin_host_manager::GrantKind::Sdk,
            session_ids: vec!["s-1".to_owned()],
            capabilities: vec!["promptAsync".to_owned()],
        }],
    }
}

fn handler(plugin_load_calls: Arc<Mutex<u32>>, hook_calls: Arc<Mutex<u32>>) -> FrameHandler {
    Box::new(move |line: &str| {
        let frame: Value = serde_json::from_str(line).expect("test transport frame");
        let Some(id) = frame["id"].as_u64() else {
            return Vec::new();
        };
        match frame["method"].as_str() {
            Some("unit/initialize") => vec![initialize_response(id)],
            Some("plugin/load") => {
                *plugin_load_calls.lock().unwrap() += 1;
                vec![
                    json!({
                        "jsonrpc": "2.0",
                        "method": "manifest/report",
                        "params": {
                            "pluginId": "demo",
                            "hooks": [{
                                "event": "chat/message", "phase": "before",
                                "hook": "chat.message", "mode": "chain"
                            }],
                            "tools": [{
                                "name": "greet",
                                "description": "Say hello",
                                "parameters": {"type":"object"}
                            }],
                            "commands": [], "subscriptions": []
                        }
                    })
                    .to_string(),
                    json!({
                        "jsonrpc": "2.0", "id": id,
                        "result": {"pluginId": "demo", "loadSeq": 1}
                    })
                    .to_string(),
                ]
            }
            Some("hook/invoke") => {
                *hook_calls.lock().unwrap() += 1;
                vec![
                    json!({
                        "jsonrpc": "2.0", "id": id,
                        "result": {"plugins": [{
                            "pluginId": "demo", "outcome": "ok",
                            "patch": [{"op": "replace", "path": "/message",
                                "value": {"text": "changed"}}]
                        }]}
                    })
                    .to_string(),
                ]
            }
            Some("unit/shutdown") => {
                vec![json!({"jsonrpc": "2.0", "id": id, "result": {}}).to_string()]
            }
            _ => vec![],
        }
    })
}

fn hook_request() -> HookInvokeRequest {
    HookInvokeRequest {
        batch: vec!["demo".to_owned()],
        hooks: Vec::new(),
        event: "chat/message".to_owned(),
        phase: HookPhase::Before,
        call_id: "c-1".to_owned(),
        data: object(json!({"message": {"text": "before"}, "parts": []})),
        undef: vec![],
        pinned: vec![],
        ctx: HookContext {
            session_id: "s-1".to_owned(),
            agent_id: Some("main".to_owned()),
            cwd: Some("test-repo".to_owned()),
            invoke: None,
            frame: None,
        },
        budget_ms: 80,
    }
}

#[tokio::test]
async fn ut_handshake_and_plugin_load_register_manifest() {
    let transport = MockTransport::new(handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0))));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    bridge.load_plugin(load_request()).await.unwrap();
    let snapshot = bridge.snapshot().await;
    assert_eq!(
        snapshot.state,
        codeagent_compatibility_plugin_host_manager::SidecarState::Ready
    );
    assert_eq!(snapshot.plugins, vec!["demo".to_owned()]);
    let sent = transport.sent().await;
    assert!(sent[0].contains("\"method\":\"unit/initialize\""));
    let plugin_request: Value = serde_json::from_str(&sent[1]).unwrap();
    assert_eq!(plugin_request["method"], "plugin/load");
    assert_eq!(
        plugin_request["params"]["grants"][0]["capabilities"][0],
        "promptAsync"
    );
}

#[tokio::test]
async fn ut_plugin_tools_are_available_after_manifest_registration() {
    let transport = MockTransport::new(handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0))));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    bridge.load_plugin(load_request()).await.unwrap();
    let tools = bridge.tools().await;
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].plugin_id, "demo");
    assert_eq!(tools[0].tool.name, "greet");
    assert_eq!(tools[0].tool.description, "Say hello");
    let _ = bridge.shutdown().await;
}

fn demo_manifest() -> String {
    json!({
        "jsonrpc": "2.0",
        "method": "manifest/report",
        "params": {
            "pluginId": "demo", "hooks": [],
            "tools": [{"name": "greet", "description": "Say hello", "parameters": {"type":"object"}}],
            "commands": [], "subscriptions": []
        }
    })
    .to_string()
}

/// 单元只回 `plugin/load`，清单由测试在之后单独送达，模拟两条通道合流后回复先到。
fn reply_only_handler(plugin_load_calls: Arc<Mutex<u32>>) -> FrameHandler {
    Box::new(move |line: &str| {
        let frame: Value = serde_json::from_str(line).expect("test transport frame");
        let Some(id) = frame["id"].as_u64() else {
            return Vec::new();
        };
        match frame["method"].as_str() {
            Some("unit/initialize") => vec![initialize_response(id)],
            Some("plugin/load") => {
                *plugin_load_calls.lock().unwrap() += 1;
                vec![
                    json!({"jsonrpc": "2.0", "id": id, "result": {"pluginId": "demo", "loadSeq": 1}})
                        .to_string(),
                ]
            }
            Some("unit/shutdown") => {
                vec![json!({"jsonrpc": "2.0", "id": id, "result": {}}).to_string()]
            }
            _ => vec![],
        }
    })
}

#[tokio::test]
async fn ut_plugin_load_waits_for_manifest_reported_after_reply() {
    let plugin_load_calls = Arc::new(Mutex::new(0));
    let transport = MockTransport::new(reply_only_handler(plugin_load_calls.clone()));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    let late = transport.clone();
    let manifest = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        late.queue(demo_manifest()).await;
    });
    bridge.load_plugin(load_request()).await.unwrap();
    manifest.await.unwrap();
    assert_eq!(bridge.snapshot().await.plugins, vec!["demo".to_owned()]);
    assert_eq!(bridge.tools().await[0].tool.name, "greet");

    transport.close_incoming().await;
    let late = transport.clone();
    let manifest = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        late.queue(demo_manifest()).await;
    });
    bridge
        .restart(codeagent_compatibility_plugin_host_manager::RestartReason::ProcessExit)
        .await
        .unwrap();
    manifest.await.unwrap();
    assert_eq!(*plugin_load_calls.lock().unwrap(), 2);
    assert_eq!(bridge.snapshot().await.plugins, vec!["demo".to_owned()]);
    let _ = bridge.shutdown().await;
}

#[tokio::test]
async fn ut_plugin_load_fails_when_manifest_never_arrives() {
    let transport = MockTransport::new(reply_only_handler(Arc::new(Mutex::new(0))));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    let error = bridge.load_plugin(load_request()).await.unwrap_err();
    assert_eq!(error.kind, SidecarErrorKind::InvalidRequest);
    assert_eq!(
        error.detail.as_deref(),
        Some("plugin manifest was not reported")
    );
    assert!(bridge.snapshot().await.plugins.is_empty());
    let _ = bridge.shutdown().await;
}

#[tokio::test]
async fn ut_hook_patch_and_tool_budget_are_forwarded() {
    let transport = MockTransport::new(handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0))));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    bridge.load_plugin(load_request()).await.unwrap();
    let response = bridge.invoke(hook_request()).await.unwrap();
    assert_eq!(response.plugins.len(), 1);
    let patch = response.plugins[0].patch.as_ref().unwrap()[0].clone();
    let mut data = json!({"message": {"text": "before"}, "parts": []});
    codeagent_compatibility_plugin_host_manager::apply_patches(
        &mut data,
        "chat/message",
        HookPhase::Before,
        &[patch],
    )
    .unwrap();
    assert_eq!(data["message"]["text"], "changed");

    let no_response = MockTransport::new(Box::new(|line: &str| {
        let frame: Value = serde_json::from_str(line).expect("test frame");
        let Some(id) = frame["id"].as_u64() else {
            return Vec::new();
        };
        if frame["method"] == "unit/initialize" {
            return vec![initialize_response(id)];
        }
        if frame["method"] == "plugin/load" {
            return vec![
                json!({
                    "jsonrpc": "2.0",
                    "method": "manifest/report",
                    "params": {"pluginId": "demo", "hooks": [], "tools": [], "commands": [], "subscriptions": []}
                })
                .to_string(),
                json!({"jsonrpc": "2.0", "id": id, "result": {"pluginId": "demo", "loadSeq": 1}}).to_string(),
            ];
        }
        if frame["method"] == "unit/shutdown" {
            return vec![json!({"jsonrpc": "2.0", "id": id, "result": {}}).to_string()];
        }
        Vec::new()
    }));
    let timed = SidecarBridge::start(policy(), no_response).await.unwrap();
    let error = timed.invoke(hook_request()).await.unwrap_err();
    assert_eq!(error.kind, SidecarErrorKind::RequestTimeout);
}

#[tokio::test]
async fn ut_event_notification_and_unbound_abort_use_contract_methods() {
    let transport = MockTransport::new(handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0))));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    let event = EventNotify {
        id: "e1.1".to_owned(),
        plugin_ids: Some(vec!["demo".to_owned()]),
        r#type: "message.created".to_owned(),
        timestamp: "2026-12-09T10:00:00Z".to_owned(),
        replayed: false,
        truncated: false,
        payload: Some(object(json!({"sessionID": "s-1"}))),
    };
    let unregistered = EventNotify {
        r#type: "message/updated".to_owned(),
        ..event.clone()
    };
    bridge.notify_event(event).await.unwrap();
    // 不在 x-cordis-events 里的事件不发给单元。
    bridge.notify_event(unregistered).await.unwrap();
    bridge.abort(AbortScope::Hook, "c-1").await.unwrap();
    let sent = transport.sent().await;
    let events = sent_with(&sent, "event/notify");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["params"]["type"], "message.created");
    assert!(sent_with(&sent, "signal/abort").is_empty());
}

#[tokio::test]
async fn ut_bad_frame_is_ignored_and_good_response_completes() {
    let bad_frame = MockTransport::new(Box::new(move |line: &str| {
        let frame: Value = serde_json::from_str(line).expect("test frame");
        let id = frame["id"].as_u64().unwrap_or(0);
        if frame["method"] == "hook/invoke" {
            return vec![
                "{not-json".to_owned(),
                json!({"jsonrpc": "2.0", "id": id, "result": {"plugins": []}}).to_string(),
            ];
        }
        if frame["method"] == "unit/initialize" {
            return vec![initialize_response(id)];
        }
        if frame["method"] == "plugin/load" {
            return vec![
                json!({
                    "jsonrpc": "2.0",
                    "method": "manifest/report",
                    "params": {"pluginId": "demo", "hooks": [], "tools": [], "commands": [], "subscriptions": []}
                })
                .to_string(),
                json!({"jsonrpc": "2.0", "id": id, "result": {"pluginId": "demo", "loadSeq": 1}}).to_string(),
            ];
        }
        if frame["method"] == "unit/shutdown" {
            return vec![json!({"jsonrpc": "2.0", "id": id, "result": {}}).to_string()];
        }
        Vec::new()
    }));
    let bridge = SidecarBridge::start(policy(), bad_frame).await.unwrap();
    let response = bridge.invoke(hook_request()).await.unwrap();
    assert_eq!(response.plugins.len(), 0);
}

#[tokio::test]
async fn ut_worker_gone_enters_degraded_after_failed_restart() {
    let transport = MockTransport::new(handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0))));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    *transport.fail_connect.lock().await = true;
    let error = bridge
        .restart(codeagent_compatibility_plugin_host_manager::RestartReason::ProcessExit)
        .await
        .unwrap_err();
    assert_eq!(error.kind, SidecarErrorKind::TransportUnavailable);
    assert_eq!(
        bridge.snapshot().await.state,
        codeagent_compatibility_plugin_host_manager::SidecarState::Degraded
    );
}

#[tokio::test]
async fn ut_successful_restart_reloads_plugins_and_rebuilds_reader() {
    let plugin_load_calls = Arc::new(Mutex::new(0));
    let hook_calls = Arc::new(Mutex::new(0));
    let transport = MockTransport::new(handler(plugin_load_calls.clone(), hook_calls.clone()));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    bridge.load_plugin(load_request()).await.unwrap();
    transport.close_incoming().await;
    bridge
        .restart(codeagent_compatibility_plugin_host_manager::RestartReason::ProcessExit)
        .await
        .unwrap();
    let response = bridge.invoke(hook_request()).await.unwrap();
    assert_eq!(
        response.plugins[0].outcome,
        codeagent_compatibility_plugin_host_manager::OutcomeKind::Ok
    );
    assert_eq!(*plugin_load_calls.lock().unwrap(), 2);
    assert_eq!(*hook_calls.lock().unwrap(), 1);
    bridge.shutdown().await.unwrap();
}

struct StaticRouter;

#[async_trait]
impl SidecarServiceRouter for StaticRouter {
    async fn call(&self, call: ServiceCall) -> Result<Value, ServiceErrorBody> {
        assert_eq!(call.method, "promptAsync");
        Ok(json!({"messageID": "m-1", "queued": true}))
    }
}

#[tokio::test]
async fn ut_sdk_service_call_routes_and_returns_result() {
    let transport = MockTransport::new(handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0))));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    bridge.set_service_router(Arc::new(StaticRouter)).await;
    bridge.load_plugin(load_request()).await.unwrap();
    let service_call = json!({
        "jsonrpc": "2.0",
        "method": "service/call",
        "params": {
            "pluginId": "demo",
            "service": "sdk",
            "method": "promptAsync",
            "args": {"sessionID": "s-1", "prompt": "hello"},
            "ctx": {"sessionID": "s-1", "agentID": "main", "frame": "callback"},
            "serviceSeq": 1,
            "callId": "c-1"
        }
    })
    .to_string();
    transport.queue(service_call).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    loop {
        let sent = transport.sent().await;
        if sent.iter().any(|line| line.contains("\"service/result\"")) {
            let result: ServiceResult = sent
                .iter()
                .rev()
                .find(|line| line.contains("\"service/result\""))
                .and_then(|line| serde_json::from_str::<Value>(line).ok())
                .and_then(|frame| serde_json::from_value(frame["params"].clone()).ok())
                .expect("service result");
            assert!(result.ok);
            assert_eq!(result.value.as_ref().unwrap()["queued"], true);
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "service result was not sent"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

struct DelayedRouter;

#[async_trait]
impl SidecarServiceRouter for DelayedRouter {
    async fn call(&self, _call: ServiceCall) -> Result<Value, ServiceErrorBody> {
        tokio::time::sleep(Duration::from_millis(200)).await;
        Ok(json!({"queued": true}))
    }
}

#[tokio::test]
async fn ut_sdk_abort_rejects_pending_service_call() {
    let transport = MockTransport::new(handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0))));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    bridge.set_service_router(Arc::new(DelayedRouter)).await;
    bridge.load_plugin(load_request()).await.unwrap();
    transport
        .queue(
            json!({
                "jsonrpc": "2.0",
                "method": "service/call",
                "params": {
                    "pluginId": "demo",
                    "service": "sdk",
                    "method": "promptAsync",
                    "args": {"sessionID": "s-1", "prompt": "hello"},
                    "ctx": {"sessionID": "s-1"},
                    "serviceSeq": 42,
                    "callId": "c-sdk-abort"
                }
            })
            .to_string(),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    bridge.abort(AbortScope::Sdk, "c-sdk-abort").await.unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    loop {
        let result = transport
            .sent()
            .await
            .into_iter()
            .rev()
            .find(|line| line.contains("\"service/result\""))
            .and_then(|line| serde_json::from_str::<Value>(&line).ok())
            .and_then(|frame| {
                serde_json::from_value::<ServiceResult>(frame["params"].clone()).ok()
            });
        if let Some(result) = result {
            assert!(!result.ok);
            assert_eq!(result.service_seq, 42);
            assert_eq!(result.error.unwrap().code, "frame.stale");
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "aborted service result was not sent"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let sent = transport.sent().await;
    let aborts = sent_with(&sent, "signal/abort");
    assert_eq!(aborts.len(), 1);
    assert_eq!(aborts[0]["params"]["requestId"], 42);
    assert_eq!(aborts[0]["params"]["callId"], "c-sdk-abort");
    assert_eq!(aborts[0]["params"]["scope"], "sdk");
    bridge.shutdown().await.unwrap();
}

#[tokio::test]
async fn ut_oversized_event_field_is_truncated() {
    let transport = MockTransport::new(handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0))));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    bridge
        .notify_event(EventNotify {
            id: "e1.large".to_owned(),
            plugin_ids: Some(vec!["demo".to_owned()]),
            r#type: "message.created".to_owned(),
            timestamp: "2026-12-10T00:00:00Z".to_owned(),
            replayed: false,
            truncated: false,
            payload: Some(object(json!({
                "sessionID": "s-1",
                "field": "x".repeat(70 * 1024),
                "nested": {
                    "inner": "x".repeat(70 * 1024),
                    "sibling": "keep",
                },
                "items": [
                    {"value": "x".repeat(70 * 1024)},
                    {"value": "keep"},
                ],
            }))),
        })
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    loop {
        let notifications = transport.sent().await;
        let notify = notifications
            .iter()
            .filter(|line| line.contains("\"event/notify\""))
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .next();
        if let Some(frame) = notify {
            assert_eq!(frame["params"]["truncated"], true);
            assert_eq!(frame["params"]["payload"]["sessionID"], "s-1");
            assert_eq!(frame["params"]["payload"]["field"]["truncated"], true);
            assert_eq!(
                frame["params"]["payload"]["nested"]["inner"]["truncated"],
                true
            );
            assert_eq!(frame["params"]["payload"]["nested"]["sibling"], "keep");
            assert_eq!(
                frame["params"]["payload"]["items"][0]["value"]["truncated"],
                true
            );
            assert_eq!(frame["params"]["payload"]["items"][1]["value"], "keep");
        }
        let truncated = notifications
            .iter()
            .filter(|line| line.contains("\"event/truncated\""))
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .next();
        if let Some(frame) = truncated {
            assert_eq!(frame["params"]["pluginId"], "demo");
            assert_eq!(frame["params"]["reason"], "field.too.large");
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "field.too.large truncation was not sent"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    bridge.shutdown().await.unwrap();
}

#[tokio::test]
async fn ut_broadcast_field_truncation_notifies_each_loaded_plugin() {
    let transport = MockTransport::new(Box::new(move |line: &str| {
        let frame: Value = serde_json::from_str(line).expect("test frame");
        let Some(id) = frame["id"].as_u64() else {
            return Vec::new();
        };
        if frame["method"] == "unit/initialize" {
            return vec![initialize_response(id)];
        }
        if frame["method"] == "plugin/load" {
            let plugin_id = frame["params"]["pluginId"]
                .as_str()
                .unwrap_or("")
                .to_owned();
            return vec![
                json!({
                    "jsonrpc": "2.0",
                    "method": "manifest/report",
                    "params": {"pluginId": plugin_id, "hooks": [], "tools": [], "commands": [], "subscriptions": []}
                })
                .to_string(),
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {"pluginId": plugin_id, "loadSeq": 1}
                })
                .to_string(),
            ];
        }
        if frame["method"] == "unit/shutdown" {
            return vec![json!({"jsonrpc": "2.0", "id": id, "result": {}}).to_string()];
        }
        Vec::new()
    }));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    let first = load_request();
    let mut second = load_request();
    second.plugin_id = "demo-2".to_owned();
    bridge.load_plugin(first).await.unwrap();
    bridge.load_plugin(second).await.unwrap();
    bridge
        .notify_event(EventNotify {
            id: "e1.broadcast".to_owned(),
            plugin_ids: None,
            r#type: "message.created".to_owned(),
            timestamp: "2026-12-10T00:00:00Z".to_owned(),
            replayed: false,
            truncated: false,
            payload: Some(object(json!({"field": "x".repeat(70 * 1024)}))),
        })
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    loop {
        let truncated_plugins = transport
            .sent()
            .await
            .iter()
            .filter(|line| line.contains("\"event/truncated\""))
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .map(|frame| {
                frame["params"]["pluginId"]
                    .as_str()
                    .unwrap_or("")
                    .to_owned()
            })
            .collect::<Vec<_>>();
        if truncated_plugins.contains(&"demo".to_owned())
            && truncated_plugins.contains(&"demo-2".to_owned())
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "broadcast truncation did not reach every loaded plugin"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    bridge.shutdown().await.unwrap();
}

/// 加载插件后，`plugin/unload` 的回复由 `unload_reply` 给出。
fn unload_replying(unload_reply: fn(u64) -> Vec<String>) -> FrameHandler {
    let base = handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0)));
    Box::new(move |line: &str| {
        let frame: Value = serde_json::from_str(line).expect("test frame");
        match (frame["method"].as_str(), frame["id"].as_u64()) {
            (Some("plugin/unload"), Some(id)) => unload_reply(id),
            _ => base(line),
        }
    })
}

#[tokio::test]
async fn ut_reply_without_result_or_error_fails_the_request() {
    let transport = MockTransport::new(unload_replying(|id| {
        vec![json!({"jsonrpc": "2.0", "id": id}).to_string()]
    }));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    bridge.load_plugin(load_request()).await.unwrap();
    let error = bridge.unload_plugin("demo").await.unwrap_err();
    assert_eq!(
        error.json_rpc.map(|rpc| rpc.code),
        Some(external_wire::boundary::INVALID_REQUEST)
    );
}

#[tokio::test]
async fn ut_reply_with_wrong_version_or_extra_method_fails_the_request() {
    for reply in [
        |id: u64| vec![json!({"jsonrpc": "1.0", "id": id, "result": {}}).to_string()],
        |id: u64| {
            vec![json!({"jsonrpc": "2.0", "id": id, "result": {}, "error": {"code": 1, "message": "x"}}).to_string()]
        },
    ] {
        let transport = MockTransport::new(unload_replying(reply));
        let bridge = SidecarBridge::start(policy(), transport.clone())
            .await
            .unwrap();
        bridge.load_plugin(load_request()).await.unwrap();
        assert!(bridge.unload_plugin("demo").await.is_err());
    }
}

struct BlockingRouter(Arc<tokio::sync::Notify>);

#[async_trait]
impl SidecarServiceRouter for BlockingRouter {
    async fn call(&self, call: ServiceCall) -> Result<Value, ServiceErrorBody> {
        if call.call_id == "c-old" {
            self.0.notified().await;
        }
        Ok(json!({"from": call.call_id}))
    }
}

fn service_call(call_id: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "method": "service/call",
        "params": {
            "pluginId": "demo",
            "service": "sdk",
            "method": "promptAsync",
            "args": {"sessionID": "s-1", "prompt": "hello"},
            "ctx": {"sessionID": "s-1"},
            "serviceSeq": 1,
            "callId": call_id
        }
    })
    .to_string()
}

fn service_results(sent: &[String]) -> Vec<Value> {
    sent.iter()
        .filter(|line| line.contains("\"service/result\""))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .map(|frame| frame["params"].clone())
        .collect()
}

#[tokio::test]
async fn ut_sdk_calls_of_a_replaced_unit_do_not_reach_the_new_one() {
    let release = Arc::new(tokio::sync::Notify::new());
    let transport = MockTransport::new(handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0))));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    bridge
        .set_service_router(Arc::new(BlockingRouter(release.clone())))
        .await;
    bridge.load_plugin(load_request()).await.unwrap();
    transport.queue(service_call("c-old")).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    transport.close_incoming().await;
    bridge
        .restart(codeagent_compatibility_plugin_host_manager::RestartReason::ProcessExit)
        .await
        .unwrap();
    // 新单元从头编号，同一个 serviceSeq 照常处理。
    transport.queue(service_call("c-new")).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    while service_results(&transport.sent().await).is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "new SDK call was dropped"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // 旧单元的调用之后才完成，结果不写给新单元。
    release.notify_waiters();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let results = service_results(&transport.sent().await);
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(results[0]["value"]["from"], "c-new");
    bridge.shutdown().await.unwrap();
}

/// 解不开的帧丢弃，后面的回复照常配对；超限帧在分帧器里处理，见 external-wire 的 boundary 测试。
#[tokio::test]
async fn ut_undecodable_frame_is_discarded_and_next_frame_runs() {
    let mut policy = policy();
    policy.max_frame_bytes = 16 * 1024 * 1024;
    let oversized = "x".repeat(16 * 1024 * 1024 + 1);
    let transport = MockTransport::new(handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0))));
    let bridge = SidecarBridge::start(policy, transport.clone())
        .await
        .unwrap();
    bridge.load_plugin(load_request()).await.unwrap();
    transport.queue(format!("{}\n", oversized)).await;
    let response = bridge.invoke(hook_request()).await.unwrap();
    assert_eq!(response.plugins.len(), 1);
    bridge.shutdown().await.unwrap();
}

#[test]
fn ut_patch_table_rejects_wrong_root_and_value() {
    let mut data = json!({"args": {}, "output": {}});
    let error = codeagent_compatibility_plugin_host_manager::apply_patches(
        &mut data,
        "tools/call",
        HookPhase::Before,
        &[HookPatch {
            op: PatchOp::Replace,
            path: "/output".to_owned(),
            value: Some(json!({})),
        }],
    )
    .unwrap_err();
    assert_eq!(error.detail, "patch root is not allowed");
}

#[tokio::test]
async fn profile_filter_covers_hooks_events_tools_sdk_and_revoked_replay() {
    use codeagent_compatibility_plugin_host_manager::{
        RestartReason, ToolContext, ToolExecuteRequest,
    };
    let enabled = Arc::new(AtomicBool::new(true));
    let active = enabled.clone();
    let transport = MockTransport::new(handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0))));
    let bridge = SidecarBridge::new_scoped(
        policy(),
        transport.clone(),
        Some(Arc::new(move |plugin, session| {
            active.load(Ordering::Acquire) && plugin == "demo" && session == "s-1"
        })),
    );
    bridge.set_service_router(Arc::new(StaticRouter)).await;
    let mut wildcard = load_request();
    wildcard.grants[0].session_ids = vec!["*".into()];
    assert!(bridge.register_plugin(wildcard.clone()).await.is_err());
    assert!(bridge.load_plugin(wildcard).await.is_err());
    bridge.register_plugin(load_request()).await.unwrap();
    assert!(!bridge.session_opened("s-2").await);
    assert!(bridge.session_opened("s-1").await);
    assert!(transport.sent().await.is_empty());
    bridge.ensure_ready().await.unwrap();
    assert!(bridge.tools().await.is_empty());
    assert!(!bridge.listens("chat/message", HookPhase::Before));
    assert!(bridge.listens_for_session("chat/message", HookPhase::Before, "s-1"));
    assert!(!bridge.listens_for_session("chat/message", HookPhase::Before, "s-2"));
    let mut allowed = hook_request();
    allowed.batch.push("foreign".into());
    assert_eq!(bridge.invoke(allowed).await.unwrap().plugins.len(), 1);
    let mut blocked = hook_request();
    blocked.ctx.session_id = "s-2".into();
    assert!(bridge.invoke(blocked).await.unwrap().plugins.is_empty());
    assert!(
        bridge
            .execute_tool(ToolExecuteRequest {
                plugin_id: "demo".into(),
                tool: "greet".into(),
                args: object(json!({})),
                context: ToolContext {
                    session_id: "s-2".into(),
                    call_id: "blocked".into(),
                    directory: ".".into(),
                    worktree: ".".into()
                },
                budget_ms: 100
            })
            .await
            .is_err()
    );
    for session in ["s-1", "s-2", ""] {
        bridge
            .notify_event(EventNotify {
                id: format!("event-{session}"),
                plugin_ids: None,
                r#type: "message.created".into(),
                timestamp: "2026-12-13T00:00:00Z".into(),
                replayed: false,
                truncated: false,
                payload: Some(object(json!({"sessionID":session}))),
            })
            .await
            .unwrap();
    }
    // A valid callback context cannot nominate a different session in its payload.
    transport
        .queue(
            json!({
                "jsonrpc":"2.0","method":"service/call","params":{
                    "pluginId":"demo","service":"sdk","method":"promptAsync",
                    "args":{"sessionID":"s-2","prompt":"not authorized"},
                    "ctx":{"sessionID":"s-1","agentID":"main","frame":"callback"},
                    "serviceSeq":"sc-mismatch","callId":"c-mismatch"
                }
            })
            .to_string(),
        )
        .await;
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            for frame in transport.sent().await {
                let frame: Value = serde_json::from_str(&frame).unwrap();
                if frame["method"] == "service/result" {
                    assert_eq!(frame["params"]["error"]["code"], "session.out_of_scope");
                    return;
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    enabled.store(false, Ordering::Release);
    transport.close_incoming().await;
    bridge.restart(RestartReason::ProcessExit).await.unwrap();
    assert!(
        bridge
            .invoke(hook_request())
            .await
            .unwrap()
            .plugins
            .is_empty()
    );
    let frames: Vec<Value> = transport
        .sent()
        .await
        .into_iter()
        .map(|s| serde_json::from_str(&s).unwrap())
        .collect();
    let hooks: Vec<_> = frames
        .iter()
        .filter(|f| f["method"] == "hook/invoke")
        .collect();
    let events: Vec<_> = frames
        .iter()
        .filter(|f| f["method"] == "event/notify")
        .collect();
    assert_eq!(
        frames
            .iter()
            .filter(|frame| frame["method"] == "plugin/load")
            .count(),
        1
    );
    assert!(bridge.snapshot().await.plugins.is_empty());
    assert!(!bridge.listens_for_session("chat/message", HookPhase::Before, "s-1"));
    assert_eq!(hooks.len(), 1);
    assert_eq!(hooks[0]["params"]["batch"], json!(["demo"]));
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["params"]["pluginIds"], json!(["demo"]));
    assert_eq!(events[0]["params"]["payload"]["sessionID"], "s-1");
    bridge.shutdown().await.unwrap();
}

/// 同一插件有两个会话。首轮按需拉起和空闲后重拉都按当前授权补投。
#[tokio::test]
async fn profile_rechecks_grants_after_idle_without_activating_foreign_sessions() {
    use codeagent_compatibility_plugin_host_manager::SidecarState;
    let enabled = Arc::new(AtomicBool::new(true));
    let active = enabled.clone();
    let transport = MockTransport::new(handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0))));
    let mut policy = policy();
    policy.idle_exit = Some(Duration::from_millis(60));
    let bridge = SidecarBridge::new_scoped(
        policy,
        transport.clone(),
        Some(Arc::new(move |plugin, session| {
            plugin == "demo"
                && (session == "s-2" || (session == "s-1" && active.load(Ordering::Acquire)))
        })),
    );
    let mut request = load_request();
    request.grants[0].session_ids.push("s-2".into());
    bridge.register_plugin(request).await.unwrap();
    assert!(!bridge.session_opened("foreign").await);
    let mut blocked = hook_request();
    blocked.ctx.session_id = "foreign".into();
    assert!(bridge.invoke(blocked).await.unwrap().plugins.is_empty());
    bridge.notify_event(created_event()).await.unwrap();
    assert!(transport.sent().await.is_empty());

    assert!(bridge.session_opened("s-1").await);
    assert_eq!(
        bridge.invoke(hook_request()).await.unwrap().plugins.len(),
        1
    );
    let initial = sent_with(&transport.sent().await, "event/notify");
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0]["params"]["replayed"], true);
    assert_eq!(initial[0]["params"]["pluginIds"], json!(["demo"]));
    bridge.session_closed("s-1").await;
    wait_for_state(&bridge, SidecarState::Stopped).await;

    bridge.notify_event(created_event()).await.unwrap();
    let mut other = created_event();
    other.payload = Some(object(json!({"sessionID":"s-2"})));
    bridge.notify_event(other).await.unwrap();
    enabled.store(false, Ordering::Release);
    assert!(!bridge.session_opened("s-1").await);
    assert!(
        bridge
            .invoke(hook_request())
            .await
            .unwrap()
            .plugins
            .is_empty()
    );
    assert_eq!(bridge.snapshot().await.state, SidecarState::Stopped);
    assert!(bridge.session_opened("s-2").await);
    let mut allowed = hook_request();
    allowed.ctx.session_id = "s-2".into();
    assert_eq!(bridge.invoke(allowed).await.unwrap().plugins.len(), 1);
    let frames = transport.sent().await;
    let loads = sent_with(&frames, "plugin/load");
    assert_eq!(loads.len(), 2);
    let grant: HookGrant = serde_json::from_value(loads[1]["params"]["grants"][0].clone()).unwrap();
    assert_eq!(grant.session_ids, ["s-2"]);
    let events = sent_with(&frames, "event/notify");
    assert_eq!(events.len(), 2);
    assert_eq!(events[1]["params"]["replayed"], true);
    assert_eq!(events[1]["params"]["payload"]["sessionID"], "s-2");
    bridge.shutdown().await.unwrap();
}

/// 单元握手时缺契约要求的方法：不进入加载，单元退出且不重启。
#[tokio::test]
async fn ut_handshake_rejects_a_unit_without_required_methods() {
    let without_tool = || -> FrameHandler {
        Box::new(|line: &str| {
            let frame: Value = serde_json::from_str(line).unwrap();
            match (frame["method"].as_str(), frame["id"].as_u64()) {
                (Some("unit/initialize"), Some(id)) => {
                    let methods: Vec<&str> = all_methods()
                        .into_iter()
                        .filter(|method| *method != "tool/execute")
                        .collect();
                    vec![initialize_with(
                        id,
                        json!(methods),
                        external_wire::boundary::PROTOCOL_VERSION,
                    )]
                }
                _ => Vec::new(),
            }
        })
    };
    let error = SidecarBridge::start(policy(), MockTransport::new(without_tool()))
        .await
        .err()
        .expect("handshake must fail");
    assert_eq!(error.kind, SidecarErrorKind::MethodMissing);
    assert!(error.detail.as_deref().unwrap().contains("tool/execute"));
    let mut error = error;
    assert_eq!(
        error.json_rpc().code,
        external_wire::boundary::METHOD_MISSING
    );
    // 第一次失败就停在 Degraded，不消耗重启次数、不再拉起。
    let transport = MockTransport::new(without_tool());
    let bridge = SidecarBridge::new(policy(), transport.clone());
    assert!(bridge.ensure_ready().await.is_err());
    assert_eq!(
        bridge.snapshot().await.state,
        codeagent_compatibility_plugin_host_manager::SidecarState::Degraded
    );
    let handshakes = sent_with(&transport.sent().await, "unit/initialize").len();
    assert!(bridge.ensure_ready().await.is_err());
    assert_eq!(
        sent_with(&transport.sent().await, "unit/initialize").len(),
        handshakes
    );
}

/// 选了别的版本的单元带着本版本不认识的字段：按版本不符处理，不当成解码失败。
#[tokio::test]
async fn ut_handshake_reads_the_version_before_decoding_strictly() {
    let newer = Box::new(|line: &str| {
        let frame: Value = serde_json::from_str(line).unwrap();
        match (frame["method"].as_str(), frame["id"].as_u64()) {
            (Some("unit/initialize"), Some(id)) => {
                let mut reply: Value =
                    serde_json::from_str(&initialize_with(id, json!(all_methods()), "0.3"))
                        .unwrap();
                reply["result"]["futureField"] = json!(true);
                vec![reply.to_string()]
            }
            _ => Vec::new(),
        }
    });
    let error = SidecarBridge::start(policy(), MockTransport::new(newer))
        .await
        .err()
        .expect("handshake must fail");
    assert_eq!(error.kind, SidecarErrorKind::ProtocolMismatch);
    assert!(error.detail.as_deref().unwrap().contains("0.3"));
}

/// 调用方取消在途调用（丢弃 future）后，计数与登记都归还，单元照常空闲退出。
#[tokio::test]
async fn ut_cancelled_request_does_not_keep_the_unit_alive() {
    let silent_hooks = Box::new({
        let inner = handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0)));
        move |line: &str| {
            if line.contains("\"hook/invoke\"") {
                return Vec::new();
            }
            inner(line)
        }
    });
    let mut policy = policy();
    policy.idle_exit = Some(Duration::from_millis(60));
    let transport = MockTransport::new(silent_hooks);
    let bridge = SidecarBridge::start(policy, transport.clone())
        .await
        .unwrap();
    bridge.load_plugin(load_request()).await.unwrap();
    let mut request = hook_request();
    request.budget_ms = 10_000;
    let cancelled = tokio::time::timeout(Duration::from_millis(30), bridge.invoke(request)).await;
    assert!(cancelled.is_err(), "the hook call must still be waiting");
    wait_for_state(
        &bridge,
        codeagent_compatibility_plugin_host_manager::SidecarState::Stopped,
    )
    .await;
    assert_eq!(bridge.snapshot().await.inflight, 0);
}

/// 空闲退出后第一次拉起失败、第二次成功：已回执的事件不再补投。
#[tokio::test]
async fn ut_event_cursors_survive_a_failed_cold_start() {
    let mut policy = policy();
    policy.idle_exit = Some(Duration::from_millis(60));
    let transport = MockTransport::new(acking(handler(
        Arc::new(Mutex::new(0)),
        Arc::new(Mutex::new(0)),
    )));
    let bridge = SidecarBridge::start(policy, transport.clone())
        .await
        .unwrap();
    bridge.load_plugin(load_request()).await.unwrap();
    bridge.notify_event(created_event()).await.unwrap();
    let event_id = sent_with(&transport.sent().await, "event/notify")[0]["params"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    while bridge.event_cursor("demo").await.as_deref() != Some(event_id.as_str()) {
        assert!(
            std::time::Instant::now() < deadline,
            "event was not acknowledged"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    wait_for_state(
        &bridge,
        codeagent_compatibility_plugin_host_manager::SidecarState::Stopped,
    )
    .await;

    *transport.fail_connect.lock().await = true;
    assert!(bridge.ensure_ready().await.is_err());
    *transport.fail_connect.lock().await = false;
    bridge.ensure_ready().await.unwrap();

    assert_eq!(
        bridge.event_cursor("demo").await.as_deref(),
        Some(event_id.as_str())
    );
    let replayed: Vec<Value> = sent_with(&transport.sent().await, "event/notify")
        .into_iter()
        .filter(|frame| frame["params"]["replayed"] == true)
        .collect();
    assert!(replayed.is_empty(), "{replayed:?}");
}

/// 离线积压超过单元的事件队列：补投按窗口等回执；单元不再回执时停下并发 event/truncated。
#[tokio::test]
async fn ut_replay_is_windowed_by_acknowledgements() {
    for ack in [true, false] {
        let inner = handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0)));
        let transport = MockTransport::new(if ack { acking(inner) } else { inner });
        let bridge = SidecarBridge::new(policy(), transport.clone());
        bridge.register_plugin(load_request()).await.unwrap();
        for _ in 0..300 {
            bridge.notify_event(created_event()).await.unwrap();
        }
        bridge.ensure_ready().await.unwrap();
        let sent = transport.sent().await;
        let replayed = sent_with(&sent, "event/notify")
            .into_iter()
            .filter(|frame| frame["params"]["replayed"] == true)
            .count();
        let truncated = sent_with(&sent, "event/truncated");
        if ack {
            assert_eq!(replayed, 300);
            assert!(truncated.is_empty(), "{truncated:?}");
        } else {
            assert_eq!(replayed, 256);
            assert_eq!(truncated.len(), 1, "{truncated:?}");
            assert_eq!(truncated[0]["params"]["pluginId"], "demo");
            assert_eq!(truncated[0]["params"]["droppedCount"], 44);
            assert_eq!(truncated[0]["params"]["reason"], "replay.stalled");
        }
    }
}

/// 第一个调用阻塞，后面的调用一直不返回。
struct FirstBlocksRouter {
    release: Arc<tokio::sync::Notify>,
    calls: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl SidecarServiceRouter for FirstBlocksRouter {
    async fn call(&self, call: ServiceCall) -> Result<Value, ServiceErrorBody> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            self.release.notified().await;
            return Ok(json!({"from": "old"}));
        }
        std::future::pending::<()>().await;
        Ok(json!({"from": call.call_id}))
    }
}

/// 新旧单元用同一个 callId：旧调用在换代后结束，不删掉新调用的取消索引。
#[tokio::test]
async fn ut_sdk_call_index_is_kept_per_generation() {
    let release = Arc::new(tokio::sync::Notify::new());
    let transport = MockTransport::new(handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0))));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    bridge
        .set_service_router(Arc::new(FirstBlocksRouter {
            release: release.clone(),
            calls: std::sync::atomic::AtomicUsize::new(0),
        }))
        .await;
    bridge.load_plugin(load_request()).await.unwrap();
    transport.queue(service_call("c-1")).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    transport.close_incoming().await;
    bridge
        .restart(codeagent_compatibility_plugin_host_manager::RestartReason::ProcessExit)
        .await
        .unwrap();
    transport.queue(service_call("c-1")).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    release.notify_waiters();
    tokio::time::sleep(Duration::from_millis(30)).await;
    bridge.abort(AbortScope::Sdk, "c-1").await.unwrap();
    let results = service_results(&transport.sent().await);
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(results[0]["ok"], false);
    assert_eq!(results[0]["error"]["code"], "frame.stale");
}
