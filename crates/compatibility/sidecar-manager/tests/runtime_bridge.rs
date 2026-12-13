//! Contract tests for the injectable sidecar runtime bridge.

use async_trait::async_trait;
use codeagent_compatibility_sidecar_manager::{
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
    async fn connect(&self) -> Result<(), codeagent_compatibility_sidecar_manager::SidecarError> {
        if *self.fail_connect.lock().await {
            return Err(codeagent_compatibility_sidecar_manager::SidecarError::kind(
                codeagent_compatibility_sidecar_manager::SidecarErrorKind::TransportUnavailable,
            ));
        }
        self.closed.store(false, Ordering::Release);
        Ok(())
    }

    async fn send(
        &self,
        frame: &str,
    ) -> Result<(), codeagent_compatibility_sidecar_manager::SidecarError> {
        self.sent.lock().await.push(frame.to_owned());
        for response in (self.handler)(frame) {
            self.incoming_tx.send(response).expect("queue receiver");
        }
        Ok(())
    }

    async fn recv(
        &self,
    ) -> Result<Option<String>, codeagent_compatibility_sidecar_manager::SidecarError> {
        if self.closed.load(Ordering::Acquire) {
            return Ok(None);
        }
        let line = self.incoming.lock().await.recv().await;
        if self.closed.load(Ordering::Acquire) || line.as_deref() == Some("__closed__") {
            return Ok(None);
        }
        Ok(line)
    }

    async fn shutdown(&self) -> Result<(), codeagent_compatibility_sidecar_manager::SidecarError> {
        Ok(())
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

fn initialize_response(id: u64) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "protocolVersion": "0.2",
            "adapters": [],
            "methods": ["unit/initialize", "plugin/load", "hook/invoke"],
            "isolation": {"envFiltered": true, "channel": "application-port"}
        }
    })
    .to_string()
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
        init: json!({}),
        grants: vec![HookGrant {
            grant_id: "g-1".to_owned(),
            kind: codeagent_compatibility_sidecar_manager::GrantKind::Sdk,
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
        data: json!({"message": {"text": "before"}, "parts": []}),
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
        codeagent_compatibility_sidecar_manager::SidecarState::Ready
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
    codeagent_compatibility_sidecar_manager::apply_patches(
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
async fn ut_event_and_abort_use_contract_methods() {
    let transport = MockTransport::new(handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0))));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    let event = EventNotify {
        id: "e1.1".to_owned(),
        plugin_ids: Some(vec!["demo".to_owned()]),
        event_type: "message/updated".to_owned(),
        timestamp: "2026-12-09T10:00:00Z".to_owned(),
        replayed: false,
        truncated: false,
        payload: Some(json!({"sessionID": "s-1"})),
    };
    bridge.notify_event(event).await.unwrap();
    bridge.abort(AbortScope::Hook, "c-1").await.unwrap();
    let sent = transport.sent().await;
    let event_frame: Value = serde_json::from_str(&sent[sent.len() - 2]).unwrap();
    let abort_frame: Value = serde_json::from_str(&sent[sent.len() - 1]).unwrap();
    assert_eq!(event_frame["method"], "event/notify");
    assert_eq!(event_frame["params"]["type"], "message/updated");
    assert_eq!(abort_frame["method"], "signal/abort");
    assert_eq!(abort_frame["params"]["scope"], "hook");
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
        .restart(codeagent_compatibility_sidecar_manager::RestartReason::ProcessExit)
        .await
        .unwrap_err();
    assert_eq!(error.kind, SidecarErrorKind::TransportUnavailable);
    assert_eq!(
        bridge.snapshot().await.state,
        codeagent_compatibility_sidecar_manager::SidecarState::Degraded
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
        .restart(codeagent_compatibility_sidecar_manager::RestartReason::ProcessExit)
        .await
        .unwrap();
    let response = bridge.invoke(hook_request()).await.unwrap();
    assert_eq!(
        response.plugins[0].outcome,
        codeagent_compatibility_sidecar_manager::OutcomeKind::Ok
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
            "serviceSeq": "sc-1",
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
                    "serviceSeq": "sc-abort",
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
            assert_eq!(result.error.unwrap().code, "frame.stale");
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "aborted service result was not sent"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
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
            event_type: "message/updated".to_owned(),
            timestamp: "2026-12-10T00:00:00Z".to_owned(),
            replayed: false,
            truncated: false,
            payload: Some(json!({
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
            })),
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
            event_type: "message/updated".to_owned(),
            timestamp: "2026-12-10T00:00:00Z".to_owned(),
            replayed: false,
            truncated: false,
            payload: Some(json!({"field": "x".repeat(70 * 1024)})),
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

#[tokio::test]
async fn ut_oversized_frame_is_discarded_and_next_frame_runs() {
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
    let error = codeagent_compatibility_sidecar_manager::apply_patches(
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
    use codeagent_compatibility_sidecar_manager::{RestartReason, ToolContext, ToolExecuteRequest};
    let enabled = Arc::new(AtomicBool::new(true));
    let active = enabled.clone();
    let transport = MockTransport::new(handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0))));
    let bridge = SidecarBridge::start_scoped(
        policy(),
        transport.clone(),
        Some(Arc::new(move |plugin, session| {
            active.load(Ordering::Acquire) && plugin == "demo" && session == "s-1"
        })),
    )
    .await
    .unwrap();
    bridge.set_service_router(Arc::new(StaticRouter)).await;
    let mut wildcard = load_request();
    wildcard.grants[0].session_ids = vec!["*".into()];
    assert!(bridge.load_plugin(wildcard).await.is_err());
    bridge.load_plugin(load_request()).await.unwrap();
    assert!(bridge.tools().await.is_empty());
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
                args: json!({}),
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
                event_type: "message.created".into(),
                timestamp: "2026-12-13T00:00:00Z".into(),
                replayed: false,
                truncated: false,
                payload: Some(json!({"sessionID":session})),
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
    assert_eq!(hooks.len(), 1);
    assert_eq!(hooks[0]["params"]["batch"], json!(["demo"]));
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["params"]["pluginIds"], json!(["demo"]));
    assert_eq!(events[0]["params"]["payload"]["sessionID"], "s-1");
    bridge.shutdown().await.unwrap();
}
