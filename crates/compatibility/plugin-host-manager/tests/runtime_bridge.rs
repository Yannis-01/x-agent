//! 使用可控传输验证 SidecarBridge 的边界契约。

use async_trait::async_trait;
use codeagent_compatibility_plugin_host_manager::standard::PERMISSION_EVENT;
use codeagent_compatibility_plugin_host_manager::{
    AbortScope, EventNotify, ExtensionPolicy, HookAudience, HookContext, HookGrant,
    HookInvokeRequest, HookPatch, HookPhase, PatchOp, PluginLoadRequest, RestartReason,
    ServiceCall, ServiceErrorBody, ServiceResult, SidecarBridge, SidecarError, SidecarErrorKind,
    SidecarPolicy, SidecarReader, SidecarServiceRouter, SidecarState, SidecarTransport,
    SidecarWriter, ToolContext, ToolExecuteRequest, UnitProcessTransport,
};
use external_wire::boundary as wire;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::{Mutex as AsyncMutex, Notify};

type FrameHandler = Box<dyn Fn(&str) -> Vec<String> + Send + Sync>;

struct MockTransport {
    incoming_tx: AsyncMutex<Option<UnboundedSender<String>>>,
    sent: Arc<AsyncMutex<Vec<String>>>,
    handler: Arc<FrameHandler>,
    fail_connect: AsyncMutex<bool>,
    starts: AtomicUsize,
    reaped: AtomicUsize,
    read_barrier: Mutex<Option<Arc<ReadBarrier>>>,
    require_retired: Mutex<Option<Arc<ReadBarrier>>>,
    write_barrier: Mutex<Option<Arc<WriteBarrier>>>,
}

impl MockTransport {
    fn new(handler: FrameHandler) -> Arc<Self> {
        Arc::new(Self {
            incoming_tx: AsyncMutex::new(None),
            sent: Arc::new(AsyncMutex::new(Vec::new())),
            handler: Arc::new(handler),
            fail_connect: AsyncMutex::new(false),
            starts: AtomicUsize::new(0),
            reaped: AtomicUsize::new(0),
            read_barrier: Mutex::new(None),
            require_retired: Mutex::new(None),
            write_barrier: Mutex::new(None),
        })
    }

    async fn close_incoming(&self) {
        self.queue("__closed__").await;
    }

    async fn sent(&self) -> Vec<String> {
        self.sent.lock().await.clone()
    }

    async fn queue(&self, line: impl Into<String>) {
        self.incoming_tx
            .lock()
            .await
            .as_ref()
            .unwrap()
            .send(line.into())
            .expect("queue receiver");
    }
}

#[async_trait]
impl SidecarTransport for MockTransport {
    async fn connect(
        &self,
    ) -> Result<(Box<dyn SidecarReader>, Box<dyn SidecarWriter>), SidecarError> {
        if *self.fail_connect.lock().await {
            return Err(codeagent_compatibility_plugin_host_manager::SidecarError::kind(
                codeagent_compatibility_plugin_host_manager::SidecarErrorKind::TransportUnavailable,
            ));
        }
        if self.starts.fetch_add(1, Ordering::SeqCst) > 0
            && let Some(barrier) = self.require_retired.lock().unwrap().take()
        {
            assert!(
                barrier.dropped.load(Ordering::Acquire),
                "新单元连接前应已回收旧 reader"
            );
        }
        let (sender, receiver) = unbounded_channel();
        *self.incoming_tx.lock().await = Some(sender.clone());
        let barrier = self.read_barrier.lock().unwrap().take();
        Ok((
            Box::new(MockReader { receiver, barrier }),
            Box::new(MockWriter {
                sender,
                sent: self.sent.clone(),
                handler: self.handler.clone(),
                barrier: self.write_barrier.lock().unwrap().take(),
            }),
        ))
    }

    async fn shutdown(&self) -> Result<(), SidecarError> {
        if self.incoming_tx.lock().await.take().is_some() {
            self.reaped.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }
}

struct MockWriter {
    sender: UnboundedSender<String>,
    sent: Arc<AsyncMutex<Vec<String>>>,
    handler: Arc<FrameHandler>,
    barrier: Option<Arc<WriteBarrier>>,
}

#[async_trait]
impl SidecarWriter for MockWriter {
    async fn send(&mut self, frame: &str) -> Result<(), SidecarError> {
        if let Some(barrier) = &self.barrier
            && frame.contains("\"callId\":\"blocked-writer\"")
        {
            barrier.entered.notify_one();
            barrier.release.notified().await;
        }
        self.sent.lock().await.push(frame.to_owned());
        for response in (self.handler)(frame) {
            self.sender
                .send(response)
                .map_err(|_| SidecarError::kind(SidecarErrorKind::WorkerGone))?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct WriteBarrier {
    entered: Notify,
    release: Notify,
}

#[derive(Default)]
struct ReadBarrier {
    entered: Notify,
    dropped: AtomicBool,
}

struct MockReader {
    receiver: UnboundedReceiver<String>,
    barrier: Option<Arc<ReadBarrier>>,
}

#[async_trait]
impl SidecarReader for MockReader {
    async fn recv(&mut self) -> Result<Option<wire::ReadFrame>, SidecarError> {
        let line = self.receiver.recv().await;
        if line.as_deref() == Some("__closed__") {
            return Ok(None);
        }
        if line.as_deref() == Some("__pause__") {
            self.barrier.as_ref().unwrap().entered.notify_one();
            std::future::pending::<()>().await;
        }
        if let Some(raw) = line
            .as_deref()
            .and_then(|line| line.strip_prefix("__raw__"))
        {
            return Ok(wire::FrameReader::with_limit(raw.as_bytes(), 1024)
                .next_frame()
                .await
                .unwrap());
        }
        Ok(line.map(|line| wire::ReadFrame::Line(line.into_bytes())))
    }
}

impl Drop for MockReader {
    fn drop(&mut self) {
        if let Some(barrier) = &self.barrier {
            barrier.dropped.store(true, Ordering::Release);
        }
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
    initialize_with(id, json!(all_methods()), wire::PROTOCOL_VERSION)
}

fn initialize_with(id: u64, methods: Value, version: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "protocolVersion": version,
            "adapters": [{"ecosystem": "codeagent", "status": "ok"}],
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
                let plugin_id = &frame["params"]["pluginId"];
                vec![
                    json!({
                        "jsonrpc": "2.0",
                        "method": "manifest/report",
                        "params": {
                            "pluginId": plugin_id,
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
                        "result": {"pluginId": plugin_id, "loadSeq": 1}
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
async fn ut_hook_patch_is_forwarded_without_abort() {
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
    assert!(sent_with(&transport.sent().await, "signal/abort").is_empty());
    bridge.shutdown().await.unwrap();
}

fn wait_for_abort_handler(
    request_written: Arc<Notify>,
    abort_written: Arc<Notify>,
) -> FrameHandler {
    let reply = handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0)));
    Box::new(move |line| {
        let frame: Value = serde_json::from_str(line).expect("test frame");
        match frame["method"].as_str() {
            Some("signal/abort") => abort_written.notify_one(),
            Some("hook/invoke") if frame["params"]["callId"] != "blocked-writer" => {
                request_written.notify_one();
            }
            Some("tool/execute") => request_written.notify_one(),
            _ => return reply(line),
        }
        vec![]
    })
}

#[tokio::test]
async fn ut_hook_timeout_sends_abort_for_the_pending_call() {
    let transport = MockTransport::new(wait_for_abort_handler(
        Arc::new(Notify::new()),
        Arc::new(Notify::new()),
    ));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    let error = bridge.invoke(hook_request()).await.unwrap_err();
    assert_eq!(error.kind, SidecarErrorKind::RequestTimeout);
    assert_eq!(bridge.snapshot().await.inflight, 0);
    assert_eq!(
        sent_with(&transport.sent().await, "signal/abort"),
        vec![json!({"jsonrpc": "2.0", "method": "signal/abort",
            "params": {"callId": "c-1", "scope": "hook", "requestId": 2}})],
    );
    bridge.shutdown().await.unwrap();
}

#[tokio::test]
async fn ut_dropping_tool_future_sends_abort_for_the_pending_call() {
    let written = Arc::new(Notify::new());
    let aborted = Arc::new(Notify::new());
    let transport = MockTransport::new(wait_for_abort_handler(written.clone(), aborted.clone()));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    bridge.load_plugin(load_request()).await.unwrap();
    let mut request = Box::pin(bridge.execute_tool(ToolExecuteRequest {
        plugin_id: "demo".to_owned(),
        tool: "greet".to_owned(),
        args: object(json!({})),
        context: ToolContext {
            session_id: "s-1".to_owned(),
            call_id: "cancelled-tool".to_owned(),
            directory: "test-repo".to_owned(),
            worktree: "test-repo".to_owned(),
        },
        budget_ms: 10_000,
    }));
    tokio::select! {
        _ = written.notified() => {},
        result = &mut request => panic!("调用过早结束：{result:?}"),
    }
    drop(request);
    tokio::time::timeout(Duration::from_secs(1), aborted.notified())
        .await
        .unwrap();
    assert_eq!(bridge.snapshot().await.inflight, 0);
    assert_eq!(
        sent_with(&transport.sent().await, "signal/abort"),
        vec![json!({"jsonrpc": "2.0", "method": "signal/abort",
            "params": {"callId": "cancelled-tool", "scope": "tool", "requestId": 3}})],
    );
    bridge.shutdown().await.unwrap();
}

#[tokio::test]
async fn ut_dropping_hook_after_reply_pairing_does_not_send_abort() {
    let written = Arc::new(Notify::new());
    let transport = MockTransport::new(wait_for_abort_handler(
        written.clone(),
        Arc::new(Notify::new()),
    ));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    let mut hook = hook_request();
    hook.budget_ms = 10_000;
    let mut request = Box::pin(bridge.invoke(hook));
    tokio::select! {
        _ = written.notified() => {},
        result = &mut request => panic!("调用过早结束：{result:?}"),
    }
    let sent = sent_with(&transport.sent().await, "hook/invoke");
    transport
        .queue(
            json!({"jsonrpc": "2.0", "id": sent[0]["id"], "result": {"plugins": []}}).to_string(),
        )
        .await;
    tokio::time::timeout(Duration::from_secs(1), async {
        while bridge.snapshot().await.inflight != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    drop(request);
    tokio::task::yield_now().await;
    assert!(sent_with(&transport.sent().await, "signal/abort").is_empty());
    bridge.shutdown().await.unwrap();
}

#[tokio::test]
async fn ut_timeout_does_not_wait_for_a_busy_writer_to_send_abort() {
    let written = Arc::new(Notify::new());
    let transport = MockTransport::new(wait_for_abort_handler(
        written.clone(),
        Arc::new(Notify::new()),
    ));
    let barrier = Arc::new(WriteBarrier::default());
    *transport.write_barrier.lock().unwrap() = Some(barrier.clone());
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    let mut first = Box::pin(bridge.invoke(hook_request()));
    tokio::select! {
        biased;
        _ = written.notified() => {},
        result = &mut first => panic!("调用过早结束：{result:?}"),
    }
    let mut hook = hook_request();
    hook.call_id = "blocked-writer".to_owned();
    hook.budget_ms = 10_000;
    let mut blocked = Box::pin(bridge.invoke(hook));
    tokio::select! {
        _ = barrier.entered.notified() => {},
        result = &mut blocked => panic!("写入过早结束：{result:?}"),
    }
    let error = tokio::time::timeout(Duration::from_secs(1), first)
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(error.kind, SidecarErrorKind::RequestTimeout);
    assert!(sent_with(&transport.sent().await, "signal/abort").is_empty());
    barrier.release.notify_one();
    blocked.await.unwrap();
    assert_eq!(bridge.snapshot().await.state, SidecarState::Ready);
    bridge.shutdown().await.unwrap();
}

#[tokio::test]
async fn ut_event_and_abort_use_contract_methods() {
    let transport = MockTransport::new(handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0))));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    // 空登记不缓冲事件：先装载插件，事件才有目标。
    bridge.load_plugin(load_request()).await.unwrap();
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
    let event_frame: Value = serde_json::from_str(&sent[sent.len() - 1]).unwrap();
    assert_eq!(event_frame["method"], "event/notify");
    assert_eq!(event_frame["params"]["type"], "message.created");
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
                    "serviceSeq": 19,
                    "callId": "c-sdk-abort"
                }
            })
            .to_string(),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    bridge.abort_service(19).await.unwrap();
    let aborts = sent_with(&transport.sent().await, wire::SIGNAL_ABORT);
    assert_eq!(aborts.len(), 1);
    assert_eq!(aborts[0]["params"]["requestId"], 19);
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
    // 空登记不缓冲事件：先装载插件，事件才有目标。
    bridge.load_plugin(load_request()).await.unwrap();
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
fn unload_replying(
    unload_reply: impl Fn(u64) -> Vec<String> + Send + Sync + 'static,
) -> FrameHandler {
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
async fn ut_unclassified_array_does_not_consume_request_seven() {
    let transport = MockTransport::new(unload_replying(|id| {
        if id != 7 {
            return vec![json!({"jsonrpc": "2.0", "id": id, "result": {}}).to_string()];
        }
        vec![
            r#"["2.0",7]"#.to_owned(),
            json!({"jsonrpc": "2.0", "id": id, "result": {}}).to_string(),
        ]
    }));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    for _ in 0..3 {
        bridge.load_plugin(load_request()).await.unwrap();
        bridge.unload_plugin("demo").await.unwrap();
    }
    let sent = transport.sent().await;
    assert_eq!(sent_with(&sent, "plugin/unload").last().unwrap()["id"], 7);
    assert!(sent.iter().any(|line| {
        let frame: Value = serde_json::from_str(line).unwrap();
        frame.get("id") == Some(&Value::Null) && frame["error"]["code"] == wire::INVALID_REQUEST
    }));
}

#[tokio::test]
async fn ut_unknown_oversize_is_dropped_without_reply_or_request_consumption() {
    let fixtures: Vec<Value> = serde_json::from_str(include_str!(
        "../../external-wire/tests/fixtures/oversized_frames.json"
    ))
    .unwrap();
    let case = fixtures
        .iter()
        .find(|case| case.get("overflowSuffix").is_some())
        .unwrap();
    let frame = format!(
        "{}{}{}{}",
        case["line"].as_str().unwrap(),
        case["overflowBody"].as_str().unwrap(),
        "x".repeat(5000),
        case["overflowSuffix"].as_str().unwrap()
    );
    let transport = MockTransport::new(unload_replying(move |id| {
        let reply = json!({"jsonrpc": "2.0", "id": id, "result": {}}).to_string();
        if id == 7 {
            vec![format!("__raw__{frame}\n"), reply]
        } else {
            vec![reply]
        }
    }));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    for _ in 0..3 {
        bridge.load_plugin(load_request()).await.unwrap();
        bridge.unload_plugin("demo").await.unwrap();
    }
    let sent = transport.sent().await;
    assert_eq!(
        sent_with(&sent, wire::PLUGIN_UNLOAD).last().unwrap()["id"],
        7
    );
    assert!(
        !sent
            .iter()
            .any(|line| line.contains("protocol.frame_too_large"))
    );
}

#[tokio::test]
async fn ut_oversized_reply_with_exponent_id_ends_request_seven() {
    let oversized = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":7e0,\"result\":\"{}\"}}\n",
        "x".repeat(5000)
    );
    let read_bytes = oversized.len() as u64;
    let transport = MockTransport::new(unload_replying(move |id| {
        if id == 7 {
            return vec![format!("__raw__{oversized}")];
        }
        vec![json!({"jsonrpc": "2.0", "id": id, "result": {}}).to_string()]
    }));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    for _ in 0..2 {
        bridge.load_plugin(load_request()).await.unwrap();
        bridge.unload_plugin("demo").await.unwrap();
    }
    bridge.load_plugin(load_request()).await.unwrap();
    let error = bridge
        .unload_plugin("demo")
        .await
        .unwrap_err()
        .json_rpc
        .unwrap();
    assert_eq!(error.code, wire::INVALID_REQUEST);
    assert_eq!(error.data.code, wire::REASON_PROTOCOL_FRAME_TOO_LARGE);
    assert_eq!(error.data.limit_bytes, Some(1024));
    assert_eq!(error.data.read_bytes, Some(read_bytes));
    assert_eq!(bridge.snapshot().await.inflight, 0);
    assert_eq!(
        transport
            .sent()
            .await
            .iter()
            .filter(|line| line.contains("protocol.frame_too_large"))
            .count(),
        0
    );
}

#[tokio::test]
async fn ut_reply_with_wrong_version_or_extra_fields_fails_the_request() {
    for (reply, code, reason) in [
        (
            json!({"jsonrpc": "1.0", "result": {}}),
            wire::INVALID_REQUEST,
            wire::REASON_PROTOCOL_INVALID_REQUEST,
        ),
        (
            json!({"jsonrpc": "2.0", "result": {}, "unexpected": true}),
            wire::INVALID_PARAMS,
            wire::REASON_PROTOCOL_INVALID_PARAMS,
        ),
        (
            json!({"jsonrpc": "2.0", "error": {"code": 1, "message": "x", "data": {"reason": "old"}}}),
            wire::INVALID_PARAMS,
            wire::REASON_PROTOCOL_INVALID_PARAMS,
        ),
        (
            json!({"jsonrpc": "2.0", "error": {"code": wire::STALE, "message": "x"}}),
            wire::INVALID_PARAMS,
            wire::REASON_PROTOCOL_INVALID_PARAMS,
        ),
        (
            json!({"jsonrpc": "2.0", "result": {}, "error": {"code": wire::STALE, "message": "x", "data": {"code": wire::REASON_FRAME_STALE}}}),
            wire::INVALID_REQUEST,
            wire::REASON_PROTOCOL_INVALID_REQUEST,
        ),
    ] {
        let transport = MockTransport::new(unload_replying(move |id| {
            let mut reply = reply.clone();
            reply["id"] = json!(id);
            vec![reply.to_string()]
        }));
        let bridge = SidecarBridge::start(policy(), transport.clone())
            .await
            .unwrap();
        bridge.load_plugin(load_request()).await.unwrap();
        let error = bridge
            .unload_plugin("demo")
            .await
            .unwrap_err()
            .json_rpc
            .unwrap();
        assert_eq!(error.code, code);
        assert_eq!(error.data.code, reason);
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

fn sdk_abort(request_id: u64) -> String {
    json!({"jsonrpc":"2.0", "method":"signal/abort", "params": {
        "requestId": request_id, "callId":"不同的业务编号", "scope":"sdk"
    }})
    .to_string()
}

#[derive(Default)]
struct CancellableRouter {
    entered: Notify,
    release: Notify,
    stopped: Notify,
    writes: AtomicUsize,
}

#[async_trait]
impl SidecarServiceRouter for CancellableRouter {
    async fn call(&self, _call: ServiceCall) -> Result<Value, ServiceErrorBody> {
        struct NotifyOnDrop<'a>(&'a Notify);
        impl Drop for NotifyOnDrop<'_> {
            fn drop(&mut self) {
                self.0.notify_one();
            }
        }
        let _notify = NotifyOnDrop(&self.stopped);
        self.entered.notify_one();
        self.release.notified().await;
        self.writes.fetch_add(1, Ordering::SeqCst);
        Ok(Value::Null)
    }
}

#[tokio::test]
async fn ut_sdk_abort_in_adjacent_frames_prevents_route_start() {
    let inner = handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0)));
    let transport = MockTransport::new(Box::new(move |line| {
        let mut replies = inner(line);
        if line.contains("\"method\":\"event/notify\"") {
            replies.extend([service_call("调用"), sdk_abort(1)]);
        }
        replies
    }));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    let router = Arc::new(CancellableRouter::default());
    bridge.set_service_router(router.clone()).await;
    bridge.load_plugin(load_request()).await.unwrap();
    bridge.notify_event(created_event()).await.unwrap();
    let results = wait_service_results(&transport, 1).await;
    assert_eq!(results[0]["error"]["code"], "frame.stale");
    assert!(
        tokio::time::timeout(Duration::from_millis(50), router.entered.notified())
            .await
            .is_err()
    );
    assert_eq!(router.writes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn ut_sdk_abort_drops_executing_route_before_write() {
    let transport = MockTransport::new(handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0))));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    let router = Arc::new(CancellableRouter::default());
    bridge.set_service_router(router.clone()).await;
    bridge.load_plugin(load_request()).await.unwrap();
    transport.queue(service_call("调用")).await;
    tokio::time::timeout(Duration::from_secs(1), router.entered.notified())
        .await
        .unwrap();
    transport.queue(sdk_abort(1)).await;
    let results = wait_service_results(&transport, 1).await;
    assert_eq!(results[0]["error"]["code"], "frame.stale");
    tokio::time::timeout(Duration::from_secs(1), router.stopped.notified())
        .await
        .unwrap();
    router.release.notify_one();
    assert_eq!(router.writes.load(Ordering::SeqCst), 0);
}

fn service_results(sent: &[String]) -> Vec<Value> {
    sent.iter()
        .filter(|line| line.contains("\"service/result\""))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .map(|frame| frame["params"].clone())
        .collect()
}

fn capability(reason: &str, plugin_id: Option<&str>, count: u64) -> String {
    let mut params = json!({"reason": reason, "count": count});
    if let Some(plugin_id) = plugin_id {
        params["pluginId"] = json!(plugin_id);
    }
    json!({"jsonrpc":"2.0", "method":"report/capability", "params": params}).to_string()
}

fn worker_rebuilt(plugin_id: Option<&str>, loaded: &[&str], failed: &[&str]) -> String {
    let mut params = json!({"loadedPluginIds": loaded, "failedPluginIds": failed});
    if let Some(plugin_id) = plugin_id {
        params["pluginId"] = json!(plugin_id);
    }
    json!({"jsonrpc":"2.0", "method":"worker/rebuilt", "params": params}).to_string()
}

#[tokio::test]
async fn ut_ordinary_rebuild_replays_buffer_and_only_security_rebuild_trips_gate() {
    let inner = handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0)));
    let replay_ack = acking(Box::new(|_| Vec::new()));
    let transport = MockTransport::new(Box::new(move |line| {
        if line.contains("\"replayed\":true") {
            replay_ack(line)
        } else {
            inner(line)
                .into_iter()
                .map(|reply| {
                    let mut frame: Value = serde_json::from_str(&reply).unwrap();
                    if frame["method"] == wire::MANIFEST_REPORT
                        && frame["params"]["pluginId"] == "other"
                    {
                        frame["params"]["hooks"]
                            .as_array_mut()
                            .unwrap()
                            .push(json!({
                                "event": PERMISSION_EVENT, "phase": "decide",
                                "hook": "permission.ask", "mode": "decide"
                            }));
                    }
                    frame.to_string()
                })
                .collect()
        }
    }));
    let mut config = policy();
    config.crash_limit = 1;
    config.security_plugin_ids.insert("security".to_owned());
    let bridge = SidecarBridge::start(config, transport.clone())
        .await
        .unwrap();
    bridge.load_plugin(load_request()).await.unwrap();
    let mut second = load_request();
    second.plugin_id = "other".to_owned();
    bridge.load_plugin(second).await.unwrap();
    assert!(
        bridge
            .declared_hook_listeners("chat/message", HookPhase::Before, HookAudience::All)
            .contains(&"other".to_owned())
    );
    for _ in 0..300 {
        bridge.notify_event(created_event()).await.unwrap();
    }
    transport
        .queue(worker_rebuilt(Some("demo"), &["demo"], &["other"]))
        .await;
    tokio::time::timeout(Duration::from_secs(2), async {
        while sent_with(&transport.sent().await, wire::EVENT_REPLAY_COMPLETE).is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(bridge.snapshot().await.plugins, ["demo"]);
    assert_eq!(
        bridge.declared_hook_listeners(PERMISSION_EVENT, HookPhase::Decide, HookAudience::All),
        ["other"]
    );
    assert_eq!(
        bridge.declared_hook_listeners("chat/message", HookPhase::Before, HookAudience::All),
        ["demo"]
    );
    assert!(
        !bridge
            .tools()
            .await
            .iter()
            .any(|tool| tool.plugin_id == "other")
    );
    assert!(
        bridge
            .capability_reports()
            .await
            .iter()
            .any(|report| report.plugin_id.as_deref() == Some("other")
                && report.reason == "plugin.failed")
    );
    assert!(bridge.event_cursor("demo").await.unwrap().ends_with(".300"));
    assert_eq!(bridge.snapshot().await.state, SidecarState::Ready);
    assert_eq!(transport.starts.load(Ordering::SeqCst), 1);
    transport
        .queue(worker_rebuilt(Some("security"), &["demo"], &[]))
        .await;
    wait_for_state(&bridge, SidecarState::Degraded).await;
    assert_eq!(
        bridge.ensure_ready().await.unwrap_err().detail.as_deref(),
        Some(wire::CAPABILITY_REASON_UNIT_CRASH_LOOP)
    );
}

#[tokio::test]
async fn ut_security_disable_and_terminal_host_report_keep_unit_degraded() {
    for reason in [
        wire::CAPABILITY_REASON_PLUGIN_DISABLED,
        wire::CAPABILITY_REASON_UNIT_CRASH_LOOP,
    ] {
        let transport =
            MockTransport::new(handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0))));
        let mut config = policy();
        config.security_plugin_ids.insert("demo".to_owned());
        let bridge = SidecarBridge::start(config, transport.clone())
            .await
            .unwrap();
        bridge.load_plugin(load_request()).await.unwrap();
        let init = sent_with(&transport.sent().await, wire::UNIT_INITIALIZE);
        assert_eq!(init[0]["params"]["securityPluginIds"], json!(["demo"]));
        transport
            .queue(capability(
                reason,
                (reason == wire::CAPABILITY_REASON_PLUGIN_DISABLED).then_some("demo"),
                1,
            ))
            .await;
        wait_for_state(&bridge, SidecarState::Degraded).await;
        assert!(
            bridge
                .hook_listeners("chat/message", HookPhase::Before)
                .contains(&"demo".to_owned())
        );
        assert!(bridge.invoke(hook_request()).await.is_err());
        assert_eq!(transport.starts.load(Ordering::SeqCst), 1);
    }
}

async fn pending_hook_id(transport: &MockTransport) -> u64 {
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if let Some(frame) = sent_with(&transport.sent().await, wire::HOOK_INVOKE).last() {
                return frame["id"].as_u64().unwrap();
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap()
}

async fn wait_service_results(transport: &MockTransport, count: usize) -> Vec<Value> {
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let results = service_results(&transport.sent().await);
            if results.len() >= count {
                return results;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn ut_callback_service_requires_an_inflight_hook_across_completion_and_restart() {
    let ready = Arc::new(Notify::new());
    let transport = MockTransport::new(wait_for_abort_handler(ready, Arc::new(Notify::new())));
    let mut config = policy();
    config.request_timeout = Duration::from_secs(1);
    let bridge = SidecarBridge::start(config, transport.clone())
        .await
        .unwrap();
    bridge.load_plugin(load_request()).await.unwrap();
    bridge
        .set_service_router(Arc::new(BlockingRouter(Arc::new(Notify::new()))))
        .await;

    let mut request = hook_request();
    request.budget_ms = 1000;
    let pending_bridge = bridge.clone();
    let pending = tokio::spawn(async move { pending_bridge.invoke(request).await });
    let id = pending_hook_id(&transport).await;
    let mut service: Value = serde_json::from_str(&service_call("c-live")).unwrap();
    service["params"]["ctx"]["invoke"] = json!(id.to_string());
    transport.queue(service.to_string()).await;
    assert_eq!(wait_service_results(&transport, 1).await[0]["ok"], true);

    transport
        .queue(json!({"jsonrpc":"2.0", "id": id, "result":{"plugins":[]}}).to_string())
        .await;
    assert!(pending.await.unwrap().is_ok());
    transport.queue(service.to_string()).await;
    assert_eq!(
        wait_service_results(&transport, 2).await[1]["error"]["code"],
        wire::REASON_FRAME_STALE
    );

    bridge.restart(RestartReason::Manual).await.unwrap();
    transport.queue(service.to_string()).await;
    assert_eq!(
        wait_service_results(&transport, 3).await[2]["error"]["code"],
        wire::REASON_FRAME_STALE
    );
    transport.queue(service_call("c-background")).await;
    assert_eq!(wait_service_results(&transport, 4).await[3]["ok"], true);
    transport
        .queue(capability(
            wire::CAPABILITY_REASON_FRAME_STALE,
            Some("demo"),
            4,
        ))
        .await;
    transport.queue(service_call("c-barrier")).await;
    wait_service_results(&transport, 5).await;
    let reports = bridge.capability_reports().await;
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].plugin_id.as_deref(), Some("demo"));
    assert_eq!(reports[0].count, Some(6));
}

#[tokio::test]
async fn ut_cancelled_retries_send_distinct_request_ids_and_reject_late_services() {
    let transport = MockTransport::new(wait_for_abort_handler(
        Arc::new(Notify::new()),
        Arc::new(Notify::new()),
    ));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    bridge.load_plugin(load_request()).await.unwrap();
    bridge
        .set_service_router(Arc::new(BlockingRouter(Arc::new(Notify::new()))))
        .await;
    for count in 1..=2 {
        let mut request = hook_request();
        request.budget_ms = 1000;
        let pending_bridge = bridge.clone();
        let pending = tokio::spawn(async move { pending_bridge.invoke(request).await });
        let id = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let sent = sent_with(&transport.sent().await, wire::HOOK_INVOKE);
                if sent.len() == count {
                    return sent[count - 1]["id"].as_u64().unwrap();
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        bridge.abort(AbortScope::Hook, "c-1").await.unwrap();
        assert_eq!(
            pending.await.unwrap().unwrap_err().registered_reason(),
            Some(wire::REASON_FRAME_STALE)
        );
        let mut service: Value = serde_json::from_str(&service_call("c-late")).unwrap();
        service["params"]["ctx"]["invoke"] = json!(id.to_string());
        transport.queue(service.to_string()).await;
        assert_eq!(
            wait_service_results(&transport, count).await[count - 1]["error"]["code"],
            wire::REASON_FRAME_STALE
        );
        let aborts = sent_with(&transport.sent().await, wire::SIGNAL_ABORT);
        assert_eq!(aborts.len(), count);
        assert_eq!(aborts[count - 1]["params"]["requestId"], id);
    }
    let aborts = sent_with(&transport.sent().await, wire::SIGNAL_ABORT);
    assert_ne!(
        aborts[0]["params"]["requestId"],
        aborts[1]["params"]["requestId"]
    );
}

#[tokio::test]
async fn ut_exit_and_worker_rebuild_share_a_gate_across_successful_cold_starts() {
    let transport = MockTransport::new(handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0))));
    let mut config = policy();
    config.crash_limit = 3;
    config.security_plugin_ids.insert("demo".to_owned());
    config.restart_backoff = Duration::from_millis(60);
    let bridge = SidecarBridge::start(config, transport.clone())
        .await
        .unwrap();
    transport.close_incoming().await;
    wait_for_state(&bridge, SidecarState::Stopped).await;
    let started = tokio::time::Instant::now();
    bridge.ensure_ready().await.unwrap();
    assert!(started.elapsed() >= Duration::from_millis(35));
    transport
        .queue(worker_rebuilt(Some("demo"), &[], &[]))
        .await;
    transport.close_incoming().await;
    wait_for_state(&bridge, SidecarState::Degraded).await;
    assert_eq!(
        bridge.ensure_ready().await.unwrap_err().detail.as_deref(),
        Some(wire::CAPABILITY_REASON_UNIT_CRASH_LOOP)
    );
    assert!(bridge.restart(RestartReason::ProcessExit).await.is_err());
    assert_eq!(transport.starts.load(Ordering::SeqCst), 2);
    assert!(
        bridge
            .capability_reports()
            .await
            .iter()
            .any(
                |report| report.reason == wire::CAPABILITY_REASON_UNIT_CRASH_LOOP
                    && report.count == Some(3)
            )
    );
}

#[tokio::test]
async fn ut_crash_window_expires_and_worker_rebuild_can_open_the_gate() {
    let transport = MockTransport::new(handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0))));
    let mut config = policy();
    config.crash_limit = 2;
    config.crash_window = Duration::from_millis(120);
    let bridge = SidecarBridge::start(config, transport.clone())
        .await
        .unwrap();
    transport.close_incoming().await;
    wait_for_state(&bridge, SidecarState::Stopped).await;
    tokio::time::sleep(Duration::from_millis(125)).await;
    bridge.ensure_ready().await.unwrap();
    transport.queue(worker_rebuilt(None, &[], &[])).await;
    transport.queue(worker_rebuilt(None, &[], &[])).await;
    wait_for_state(&bridge, SidecarState::Degraded).await;
    assert_eq!(transport.starts.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn ut_disabled_plugin_is_omitted_from_hook_event_and_reload() {
    let transport = MockTransport::new(handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0))));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    bridge.load_plugin(load_request()).await.unwrap();
    transport
        .queue(capability(
            wire::CAPABILITY_REASON_PLUGIN_DISABLED,
            Some("demo"),
            1,
        ))
        .await;
    transport.queue(service_call("c-barrier")).await;
    wait_service_results(&transport, 1).await;
    assert!(bridge.snapshot().await.plugins.is_empty());
    let mut request = hook_request();
    let error = bridge.invoke(request.clone()).await.unwrap_err();
    assert_eq!(
        error.detail.as_deref(),
        Some(wire::CAPABILITY_REASON_PLUGIN_DISABLED)
    );
    request.batch.push("healthy".to_owned());
    bridge.invoke(request).await.unwrap();
    let mut event = created_event();
    event.plugin_ids = Some(vec!["demo".to_owned(), "healthy".to_owned()]);
    bridge.notify_event(event).await.unwrap();
    let mut event = created_event();
    event.plugin_ids = Some(vec!["demo".to_owned()]);
    bridge.notify_event(event).await.unwrap();
    bridge.restart(RestartReason::Manual).await.unwrap();
    let sent = transport.sent().await;
    assert_eq!(
        sent_with(&sent, wire::HOOK_INVOKE)[0]["params"]["batch"],
        json!(["healthy"])
    );
    let events = sent_with(&sent, wire::EVENT_NOTIFY);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["params"]["pluginIds"], json!(["healthy"]));
    assert_eq!(
        bridge.snapshot().await.last_event_id.as_deref(),
        Some(events[0]["params"]["id"].as_str().unwrap())
    );
    assert_eq!(sent_with(&sent, wire::PLUGIN_LOAD).len(), 1);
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

/// 非 JSON 帧产生无法配对的解析错误，后面的回复照常配对。
#[tokio::test]
async fn ut_non_json_frame_returns_parse_error_with_null_id() {
    let transport = MockTransport::new(handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0))));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    bridge.load_plugin(load_request()).await.unwrap();
    transport.queue("{非法 JSON").await;
    let response = bridge.invoke(hook_request()).await.unwrap();
    assert_eq!(response.plugins.len(), 1);
    let replies: Vec<Value> = transport
        .sent()
        .await
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|frame: &Value| frame.get("error").is_some())
        .collect();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].get("id"), Some(&Value::Null));
    assert_eq!(replies[0]["error"]["code"], wire::PARSE_ERROR);
    assert_eq!(
        replies[0]["error"]["data"]["code"],
        wire::REASON_PROTOCOL_PARSE
    );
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
    assert!(bridge.listens_for_session(
        "chat/message",
        HookPhase::Before,
        "s-1",
        HookAudience::All
    ));
    assert!(!bridge.listens_for_session(
        "chat/message",
        HookPhase::Before,
        "s-2",
        HookAudience::All
    ));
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
                    "serviceSeq":1,"callId":"c-mismatch"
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
    assert!(!bridge.listens_for_session(
        "chat/message",
        HookPhase::Before,
        "s-1",
        HookAudience::All
    ));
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
                    vec![initialize_with(id, json!(methods), wire::PROTOCOL_VERSION)]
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

/// 选了旧版本的单元带着本版本不认识的字段时按版本不符处理。
#[tokio::test]
async fn ut_handshake_reads_the_version_before_decoding_strictly() {
    let older = Box::new(|line: &str| {
        let frame: Value = serde_json::from_str(line).unwrap();
        match (frame["method"].as_str(), frame["id"].as_u64()) {
            (Some("unit/initialize"), Some(id)) => {
                let mut reply: Value =
                    serde_json::from_str(&initialize_with(id, json!(all_methods()), "0.2"))
                        .unwrap();
                reply["result"]["futureField"] = json!(true);
                vec![reply.to_string()]
            }
            _ => Vec::new(),
        }
    });
    let error = SidecarBridge::start(policy(), MockTransport::new(older))
        .await
        .err()
        .expect("handshake must fail");
    assert_eq!(error.kind, SidecarErrorKind::ProtocolMismatch);
    assert!(error.detail.as_deref().unwrap().contains("0.2"));
}

#[tokio::test]
async fn ut_handshake_error_replies_degrade_without_restarting() {
    for (code, reason, kind) in [
        (
            wire::PROTOCOL_MISMATCH,
            wire::REASON_UNIT_PROTOCOL_MISMATCH,
            SidecarErrorKind::ProtocolMismatch,
        ),
        (
            wire::METHOD_MISSING,
            wire::REASON_UNIT_METHOD_MISSING,
            SidecarErrorKind::MethodMissing,
        ),
    ] {
        let transport = MockTransport::new(Box::new(move |line| {
            let frame: Value = serde_json::from_str(line).unwrap();
            assert_eq!(
                frame["params"]["protocolVersions"],
                json!([wire::PROTOCOL_VERSION])
            );
            vec![json!({"jsonrpc": "2.0", "id": frame["id"], "error": {
                "code": code, "message": "握手拒绝", "data": {"code": reason, "details": ["示例"]}
            }}).to_string()]
        }));
        let bridge = SidecarBridge::new(policy(), transport.clone());
        bridge.register_plugin(load_request()).await.unwrap();
        let error = bridge.ensure_ready().await.unwrap_err();
        assert_eq!(error.kind, kind);
        let rpc = error.json_rpc.unwrap();
        assert_eq!(rpc.code, code);
        let data = rpc.data;
        assert_eq!(data.code, reason);
        assert_eq!(data.extra["details"], json!(["示例"]));
        assert_eq!(bridge.snapshot().await.state, SidecarState::Degraded);
        assert!(bridge.ensure_ready().await.is_err());
        assert!(sent_with(&transport.sent().await, "plugin/load").is_empty());
        assert_eq!(transport.starts.load(Ordering::SeqCst), 1);
        assert_eq!(transport.reaped.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn ut_unsupported_codeagent_adapter_prevents_plugin_load() {
    for status in ["unsupported", "future-status"] {
        let transport = MockTransport::new(Box::new(move |line| {
            let frame: Value = serde_json::from_str(line).unwrap();
            let mut response: Value =
                serde_json::from_str(&initialize_response(frame["id"].as_u64().unwrap())).unwrap();
            response["result"]["adapters"] = json!([
                {"ecosystem": "codeagent", "status": status},
                {"ecosystem": "other", "status": "ok"}
            ]);
            vec![response.to_string()]
        }));
        let bridge = SidecarBridge::new(policy(), transport.clone());
        bridge.register_plugin(load_request()).await.unwrap();
        let error = bridge.ensure_ready().await.unwrap_err();
        assert_eq!(error.kind, SidecarErrorKind::AdapterUnsupported, "{status}");
        assert!(error.detail.unwrap().contains("codeagent"));
        assert_eq!(bridge.snapshot().await.state, SidecarState::Degraded);
        assert!(sent_with(&transport.sent().await, "plugin/load").is_empty());
        assert_eq!(transport.reaped.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn ut_empty_hook_batch_has_no_loaded_plugins() {
    let transport = MockTransport::new(Box::new(|_| Vec::new()));
    let bridge = SidecarBridge::new(policy(), transport.clone());
    let mut request = hook_request();
    request.batch.clear();
    let error = bridge.invoke(request).await.unwrap_err();
    assert_eq!(error.kind, SidecarErrorKind::WorkerGone);
    assert_eq!(error.detail.as_deref(), Some("no loaded plugins"));
    assert_eq!(transport.starts.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn ut_cold_start_continues_after_one_plugin_load_times_out() {
    let base = handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0)));
    let transport = MockTransport::new(Box::new(move |line| {
        let frame: Value = serde_json::from_str(line).unwrap();
        if frame["method"] == wire::PLUGIN_LOAD && frame["params"]["pluginId"] == "slow" {
            return Vec::new();
        }
        base(line)
    }));
    let mut policy = policy();
    policy.idle_exit = None;
    let bridge = SidecarBridge::new(policy, transport);
    bridge
        .register_plugin(PluginLoadRequest {
            plugin_id: "slow".to_owned(),
            ..load_request()
        })
        .await
        .unwrap();
    bridge.register_plugin(load_request()).await.unwrap();

    let failures = bridge.ensure_ready().await.unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].0, "slow");
    assert_eq!(failures[0].1.kind, SidecarErrorKind::RequestTimeout);
    let snapshot = bridge.snapshot().await;
    assert_eq!(snapshot.state, SidecarState::Ready);
    assert_eq!(snapshot.plugins, ["demo"]);
    assert!(bridge.capability_reports().await.iter().any(|report| {
        report.reason == wire::REASON_PLUGIN_FAILED && report.plugin_id.as_deref() == Some("slow")
    }));
    bridge.shutdown().await.unwrap();
}

struct LoadWarning {
    target: &'static str,
    fields: BTreeMap<&'static str, String>,
}

struct CaptureLoadWarnings(Arc<Mutex<Vec<LoadWarning>>>);

impl tracing::Subscriber for CaptureLoadWarnings {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.is_event() && *metadata.level() == tracing::Level::WARN
    }

    fn event(&self, event: &tracing::Event<'_>) {
        let mut fields = BTreeMap::new();
        event.record(
            &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                fields.insert(field.name(), format!("{value:?}"));
            },
        );
        if fields
            .get("message")
            .is_some_and(|message| message.contains("CodeAgent extension load failed"))
        {
            self.0.lock().unwrap().push(LoadWarning {
                target: event.metadata().target(),
                fields,
            });
        }
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        unreachable!()
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn ut_cold_start_reports_plugin_load_rpc_error() {
    const REMOTE_DETAIL: &str = "private load failure detail";
    let warnings = Arc::new(Mutex::new(Vec::new()));
    let _capture = tracing::subscriber::set_default(CaptureLoadWarnings(warnings.clone()));
    let base = handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0)));
    let transport = MockTransport::new(Box::new(move |line| {
        let frame: Value = serde_json::from_str(line).unwrap();
        if frame["method"] == wire::PLUGIN_LOAD && frame["params"]["pluginId"] == "broken" {
            return vec![
                json!({"jsonrpc": "2.0", "id": frame["id"], "error": {
                    "code": wire::PLUGIN_FAILED, "message": REMOTE_DETAIL,
                    "data": {"code": wire::REASON_PLUGIN_FAILED}
                }})
                .to_string(),
            ];
        }
        base(line)
    }));
    let mut config = policy();
    config.security_plugin_ids.insert("broken".to_owned());
    let bridge = SidecarBridge::new(config, transport);
    bridge
        .register_plugin(PluginLoadRequest {
            plugin_id: "broken".to_owned(),
            ..load_request()
        })
        .await
        .unwrap();
    bridge.register_plugin(load_request()).await.unwrap();

    let failures = bridge.ensure_ready().await.unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].0, "broken");
    assert_eq!(failures[0].1.kind, SidecarErrorKind::Internal);
    assert_eq!(failures[0].1.detail.as_deref(), Some(REMOTE_DETAIL));
    assert_eq!(bridge.snapshot().await.plugins, ["demo"]);
    let reports = bridge.capability_reports().await;
    for reason in [wire::REASON_PLUGIN_FAILED, "plugin.security_unavailable"] {
        assert!(reports.iter().any(|report| {
            report.reason == reason
                && report.plugin_id.as_deref() == Some("broken")
                && report.detail.is_none()
                && report.count == Some(1)
        }));
    }
    {
        let warnings = warnings.lock().unwrap();
        assert_eq!(warnings.len(), 1);
        let warning = &warnings[0];
        assert_eq!(warning.target, "codeagent_extension_sidecar");
        assert_eq!(
            warning.fields.keys().copied().collect::<Vec<_>>(),
            [
                "error.type",
                "message",
                "plugin.id",
                "rpc.error_code",
                "rpc.reason_code"
            ]
        );
        assert_eq!(warning.fields["error.type"], "Internal");
        assert_eq!(warning.fields["plugin.id"], "\"broken\"");
        assert_eq!(
            warning.fields["rpc.error_code"],
            wire::PLUGIN_FAILED.to_string()
        );
        assert_eq!(warning.fields["rpc.reason_code"], "\"plugin.failed\"");
        assert!(
            warning
                .fields
                .values()
                .all(|value| !value.contains(REMOTE_DETAIL))
        );
    }
    bridge.shutdown().await.unwrap();
}

#[tokio::test]
async fn ut_restart_continues_after_one_plugin_load_times_out() {
    let base = handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0)));
    let slow_loads = AtomicUsize::new(0);
    let transport = MockTransport::new(Box::new(move |line| {
        let frame: Value = serde_json::from_str(line).unwrap();
        if frame["method"] == wire::PLUGIN_LOAD
            && frame["params"]["pluginId"] == "slow"
            && slow_loads.fetch_add(1, Ordering::SeqCst) > 0
        {
            return Vec::new();
        }
        base(line)
    }));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    bridge
        .load_plugin(PluginLoadRequest {
            plugin_id: "slow".to_owned(),
            ..load_request()
        })
        .await
        .unwrap();
    bridge.load_plugin(load_request()).await.unwrap();

    bridge.restart(RestartReason::Manual).await.unwrap();
    assert_eq!(transport.starts.load(Ordering::SeqCst), 2);
    let snapshot = bridge.snapshot().await;
    assert_eq!(snapshot.state, SidecarState::Ready);
    assert_eq!(snapshot.plugins, ["demo"]);
    assert!(bridge.capability_reports().await.iter().any(|report| {
        report.reason == wire::REASON_PLUGIN_FAILED && report.plugin_id.as_deref() == Some("slow")
    }));
    let response = bridge.invoke(hook_request()).await.unwrap();
    assert_eq!(
        response.plugins[0].outcome,
        codeagent_compatibility_plugin_host_manager::OutcomeKind::Ok
    );
    bridge.shutdown().await.unwrap();
}

#[tokio::test]
async fn ut_cancelling_cold_start_waiter_leaves_lifecycle_owned_by_manager() {
    for method in ["unit/initialize", "plugin/load"] {
        for complete in [true, false] {
            let entered = Arc::new(Notify::new());
            let replies = Arc::new(Mutex::new(Vec::new()));
            let base = handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0)));
            let transport = MockTransport::new(Box::new({
                let entered = entered.clone();
                let replies = replies.clone();
                move |line| {
                    let frame: Value = serde_json::from_str(line).unwrap();
                    let response = base(line);
                    if frame["method"] == method {
                        *replies.lock().unwrap() = response;
                        entered.notify_one();
                        Vec::new()
                    } else {
                        response
                    }
                }
            }));
            let mut policy = policy();
            policy.idle_exit = None;
            policy.init_timeout = Duration::from_millis(200);
            policy.request_timeout = Duration::from_millis(200);
            let bridge = SidecarBridge::new(policy, transport.clone());
            bridge.register_plugin(load_request()).await.unwrap();
            let caller = tokio::spawn({
                let bridge = bridge.clone();
                async move { bridge.ensure_ready().await }
            });
            tokio::time::timeout(Duration::from_secs(2), entered.notified())
                .await
                .unwrap();
            assert_eq!(bridge.snapshot().await.state, SidecarState::Starting);
            caller.abort();
            assert!(caller.await.unwrap_err().is_cancelled());
            if complete {
                let replies = std::mem::take(&mut *replies.lock().unwrap());
                for reply in replies {
                    transport.queue(reply).await;
                }
            }
            if complete || method == "plugin/load" {
                wait_for_state(&bridge, SidecarState::Ready).await;
                let expected: &[&str] = if complete { &["demo"] } else { &[] };
                assert_eq!(bridge.snapshot().await.plugins, expected);
                bridge.clone().shutdown().await.unwrap();
            } else {
                wait_for_state(&bridge, SidecarState::Stopped).await;
            }
            assert_eq!(bridge.snapshot().await.inflight, 0);
            assert_eq!(transport.starts.load(Ordering::SeqCst), 1);
            assert_eq!(transport.reaped.load(Ordering::SeqCst), 1);
        }
    }
}

#[tokio::test]
async fn ut_replacement_joins_the_reader_paused_between_frames() {
    let transport = MockTransport::new(handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0))));
    let barrier = Arc::new(ReadBarrier::default());
    *transport.read_barrier.lock().unwrap() = Some(barrier.clone());
    *transport.require_retired.lock().unwrap() = Some(barrier.clone());
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    bridge.set_service_router(Arc::new(StaticRouter)).await;
    bridge.load_plugin(load_request()).await.unwrap();
    transport.queue("__pause__").await;
    tokio::time::timeout(Duration::from_secs(2), barrier.entered.notified())
        .await
        .unwrap();
    bridge.restart(RestartReason::Manual).await.unwrap();
    assert_eq!(transport.starts.load(Ordering::SeqCst), 2);
    transport.queue(service_call("c-new")).await;
    tokio::time::timeout(Duration::from_secs(2), async {
        while service_results(&transport.sent().await).is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(service_results(&transport.sent().await)[0]["ok"], true);
    bridge.shutdown().await.unwrap();
}

#[tokio::test]
async fn ut_write_deadline_reaps_a_peer_that_has_stopped_reading() {
    let node = std::env::var("CODEAGENT_SIDECAR_NODE").unwrap_or_else(|_| "node".to_owned());
    let entry =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/nonreading-unit.mjs");
    let entry = entry.to_str().unwrap();
    let pid_file = tempfile::tempdir().unwrap();
    let pid_file_path = pid_file.path().join("pid");
    let transport = UnitProcessTransport::new(&node, entry)
        .with_env("TEST_UNIT_METHODS", &json!(all_methods()).to_string())
        .with_env("TEST_UNIT_PID_FILE", pid_file_path.to_str().unwrap());
    let mut policy = SidecarPolicy::new(&node, entry, "workspace");
    policy.shutdown_timeout = Duration::from_millis(150);
    policy.idle_exit = None;
    let bridge = SidecarBridge::start(policy, Arc::new(transport))
        .await
        .unwrap();
    let mut request = hook_request();
    request.budget_ms = 500;
    request
        .data
        .insert("large".to_owned(), json!("x".repeat(8 * 1024 * 1024)));
    let error = tokio::time::timeout(Duration::from_secs(3), bridge.invoke(request))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(error.kind, SidecarErrorKind::RequestTimeout);
    assert_eq!(error.detail.as_deref(), Some("channel write timed out"));
    wait_for_state(&bridge, SidecarState::Stopped).await;
    assert_eq!(bridge.snapshot().await.inflight, 0);
    #[cfg(unix)]
    {
        let pid = std::fs::read_to_string(pid_file_path)
            .unwrap()
            .parse::<libc::pid_t>()
            .unwrap();
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
    }
    bridge.ensure_ready().await.unwrap();
    let error = tokio::time::timeout(Duration::from_secs(3), bridge.shutdown())
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(error.kind, SidecarErrorKind::RequestTimeout);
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

#[tokio::test]
async fn ut_offline_overflow_replays_per_plugin_gaps_before_events() {
    let inner = handler(Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0)));
    let transport = MockTransport::new(acking(inner));
    let bridge = SidecarBridge::new(policy(), transport.clone());
    for plugin_id in ["demo", "first-only", "retained-only"] {
        let mut request = load_request();
        request.plugin_id = plugin_id.to_owned();
        bridge.register_plugin(request).await.unwrap();
    }
    for targets in [&["demo"][..], &["first-only"], &["demo"]] {
        let mut event = created_event();
        event.plugin_ids = Some(targets.iter().map(|target| (*target).to_owned()).collect());
        bridge.notify_event(event).await.unwrap();
    }
    for _ in 0..4096 {
        bridge.notify_event(created_event()).await.unwrap();
    }
    assert!(transport.sent().await.is_empty());
    bridge.ensure_ready().await.unwrap();
    let sent = transport.sent().await;
    let replayed = sent_with(&sent, "event/notify");
    assert_eq!(replayed.len(), 4096);
    let first_replay = replayed[0]["params"]["id"].as_str().unwrap();
    let (epoch, first_sequence) = first_replay.split_once('.').unwrap();
    assert_eq!(first_sequence, "4");
    let gaps = sent_with(&sent, "event/truncated");
    assert_eq!(gaps.len(), 2);
    for (plugin_id, sequence, through, count) in [("demo", 1, 3, 2), ("first-only", 2, 2, 1)] {
        let gap = gaps
            .iter()
            .find(|frame| frame["params"]["pluginId"] == plugin_id)
            .unwrap();
        assert_eq!(gap["params"]["cursor"], format!("{epoch}.{sequence}"));
        assert_eq!(gap["params"]["through"], format!("{epoch}.{through}"));
        assert_eq!(gap["params"]["droppedCount"], count);
        assert_eq!(gap["params"]["reason"], "queue.overflow");
    }
    let first_event = sent
        .iter()
        .position(|line| line.contains("\"event/notify\""))
        .unwrap();
    assert_eq!(sent_with(&sent[..first_event], "event/truncated").len(), 2);
    bridge.restart(RestartReason::Manual).await.unwrap();
    assert_eq!(
        sent_with(&transport.sent().await, "event/truncated").len(),
        2
    );
    bridge.shutdown().await.unwrap();
}

#[tokio::test]
async fn ut_scoped_overflow_does_not_replay_gaps_for_revoked_sessions() {
    let secondary_allowed = Arc::new(AtomicBool::new(true));
    let scope = secondary_allowed.clone();
    let transport = MockTransport::new(acking(handler(
        Arc::new(Mutex::new(0)),
        Arc::new(Mutex::new(0)),
    )));
    let bridge = SidecarBridge::new_scoped(
        policy(),
        transport.clone(),
        Some(Arc::new(move |plugin, session| {
            plugin == "demo"
                && (session == "s-1" || (session == "s-2" && scope.load(Ordering::Acquire)))
        })),
    );
    let mut request = load_request();
    request.grants[0].session_ids.push("s-2".to_owned());
    bridge.register_plugin(request).await.unwrap();
    for session in ["s-1", "s-2", "s-1"] {
        let mut event = created_event();
        event.payload = Some(object(json!({"sessionID": session})));
        bridge.notify_event(event).await.unwrap();
    }
    for _ in 0..4096 {
        bridge.notify_event(created_event()).await.unwrap();
    }
    secondary_allowed.store(false, Ordering::Release);
    bridge.ensure_ready().await.unwrap();
    let sent = transport.sent().await;
    let first_event = sent
        .iter()
        .position(|line| line.contains("\"event/notify\""))
        .unwrap();
    let gaps = sent_with(&sent[..first_event], "event/truncated");
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0]["params"]["droppedCount"], 2);
    assert_eq!(gaps[0]["params"]["reason"], "queue.overflow");
    bridge.shutdown().await.unwrap();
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
    let before_abort = transport.sent().await;
    bridge.abort(AbortScope::Sdk, "unknown").await.unwrap();
    assert_eq!(transport.sent().await, before_abort);

    bridge.abort(AbortScope::Sdk, "c-1").await.unwrap();
    let sent = transport.sent().await;
    let aborts = sent_with(&sent, wire::SIGNAL_ABORT);
    assert_eq!(aborts.len(), 1);
    assert_eq!(
        aborts[0]["params"],
        json!({"scope": "sdk", "callId": "c-1", "requestId": 1})
    );
    let results = service_results(&sent);
    assert_eq!(results.len(), 1, "{results:?}");
    assert_eq!(results[0]["serviceSeq"], 1);
    assert_eq!(results[0]["ok"], false);
    assert_eq!(results[0]["error"]["code"], "frame.stale");

    bridge.abort(AbortScope::Sdk, "c-1").await.unwrap();
    assert_eq!(transport.sent().await, sent);
}

// ---------------------------------------------------------------------------
// 插件扩展：登记、会话策略、清理与工具
// ---------------------------------------------------------------------------

fn ext_policy() -> SidecarPolicy {
    let mut policy = SidecarPolicy::new("node", "test-sidecar.mjs", "test-workspace");
    policy.init_timeout = Duration::from_secs(1);
    policy.request_timeout = Duration::from_millis(200);
    policy.shutdown_timeout = Duration::from_millis(80);
    policy.restart_attempts = 2;
    policy.restart_backoff = Duration::from_millis(1);
    policy.allowed_entries = Vec::new();
    policy
}

fn ext_request(
    plugin_id: &str,
    entry: &std::path::Path,
    root: &std::path::Path,
) -> PluginLoadRequest {
    PluginLoadRequest {
        plugin_id: plugin_id.to_owned(),
        ecosystem: "codeagent".to_owned(),
        entry: entry.to_string_lossy().into_owned(),
        directory: root.to_string_lossy().into_owned(),
        worktree: root.to_string_lossy().into_owned(),
        scope: "user".to_owned(),
        source_digest: None,
        init: object(json!({
            "plugin": {
                "name": "demo",
                "version": "1.0.0",
                "marketplace": "team",
                "scope": "user",
                "root": root.to_string_lossy(),
            }
        })),
        grants: vec![HookGrant {
            grant_id: "plugin-extension-sdk".to_owned(),
            kind: codeagent_compatibility_plugin_host_manager::GrantKind::Sdk,
            session_ids: vec!["*".to_owned()],
            capabilities: vec!["promptAsync".to_owned()],
        }],
    }
}

fn scoped(transport: Arc<MockTransport>, allow: bool) -> SidecarBridge {
    let filter: Arc<codeagent_compatibility_plugin_host_manager::SessionFilter> =
        Arc::new(move |_plugin: &str, _session: &str| allow);
    SidecarBridge::new_scoped(ext_policy(), transport, Some(filter))
}

fn plugin_root() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("demo");
    let extensions = root.join("extensions");
    std::fs::create_dir_all(&extensions).unwrap();
    let entry = extensions.join("a.ts");
    std::fs::write(&entry, "export {}\n").unwrap();
    (directory, root, entry)
}

/// 规范化后的路径，去掉 Windows 的 verbatim 前缀，与桥接层的写法一致。
fn canonical(path: &std::path::Path) -> std::path::PathBuf {
    let text = std::fs::canonicalize(path)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    match text.strip_prefix(r"\\?\") {
        Some(rest) => std::path::PathBuf::from(rest),
        None => std::path::PathBuf::from(text),
    }
}

fn unload_error_handler(fail: Arc<AtomicBool>) -> FrameHandler {
    Box::new(move |line: &str| {
        let frame: Value = serde_json::from_str(line).expect("test transport frame");
        let Some(id) = frame["id"].as_u64() else {
            return Vec::new();
        };
        match frame["method"].as_str() {
            Some("unit/initialize") => vec![initialize_response(id)],
            Some("plugin/load") => {
                let plugin_id = &frame["params"]["pluginId"];
                vec![
                    json!({
                        "jsonrpc": "2.0",
                        "method": "manifest/report",
                        "params": {
                            "pluginId": plugin_id,
                            "hooks": [],
                            "tools": [{
                                "name": "lookup",
                                "description": "Look up",
                                "parameters": {"type": "object"}
                            }],
                            "commands": [], "subscriptions": []
                        }
                    })
                    .to_string(),
                    json!({
                        "jsonrpc": "2.0", "id": id,
                        "result": {"pluginId": plugin_id, "loadSeq": 1}
                    })
                    .to_string(),
                ]
            }
            Some("plugin/unload") if fail.load(Ordering::SeqCst) => vec![
                json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": {"code": -32000, "message": "unload rejected"}
                })
                .to_string(),
            ],
            Some("plugin/unload") => vec![
                json!({
                    "jsonrpc": "2.0", "id": id, "result": {}
                })
                .to_string(),
            ],
            Some("unit/shutdown") => {
                vec![json!({"jsonrpc": "2.0", "id": id, "result": {}}).to_string()]
            }
            _ => Vec::new(),
        }
    })
}

#[tokio::test]
async fn ut_plugin_extension_registration_records_policy_and_whitelist() {
    let (_directory, root, entry) = plugin_root();
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    let bridge = SidecarBridge::new(ext_policy(), transport.clone());
    bridge
        .register_plugin_extension(
            ext_request(
                "plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts",
                &entry,
                &root,
            ),
            ExtensionPolicy {
                project: None,
                root: root.clone(),
            },
        )
        .await
        .unwrap();

    assert!(bridge.has_registered_plugins());
    assert_eq!(
        bridge.plugin_root("plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts"),
        Some(root)
    );
    assert_eq!(transport.starts.load(Ordering::SeqCst), 0);
    assert!(bridge.snapshot().await.plugins.is_empty());
}

#[tokio::test]
async fn ut_enabling_plugin_loads_into_running_unit() {
    let (_directory, root, entry) = plugin_root();
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    let bridge = SidecarBridge::start(ext_policy(), transport.clone())
        .await
        .unwrap();
    let before = transport.sent().await.len();
    bridge
        .register_plugin_extension(
            ext_request(
                "plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts",
                &entry,
                &root,
            ),
            ExtensionPolicy {
                project: None,
                root: root.clone(),
            },
        )
        .await
        .unwrap();

    let sent = transport.sent().await;
    assert_eq!(sent_with(&sent, "plugin/load").len(), 1);
    assert_eq!(sent.len(), before + 1);
    assert_eq!(
        bridge.snapshot().await.plugins,
        vec!["plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts".to_owned()]
    );
}

#[tokio::test]
async fn ut_extension_registration_rejects_directory_mismatch() {
    let (_directory, root, entry) = plugin_root();
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    let bridge = SidecarBridge::new(ext_policy(), transport.clone());
    bridge
        .register_plugin_extension(
            ext_request(
                "plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts",
                &entry,
                &root,
            ),
            ExtensionPolicy {
                project: None,
                root: root.clone(),
            },
        )
        .await
        .unwrap();

    // 同 ID 再次注册：directory 与策略根目录不一致，必须被拒绝。
    let other = _directory.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let mut mismatched = ext_request(
        "plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts",
        &entry,
        &other,
    );
    mismatched.worktree = other.to_string_lossy().into_owned();
    let error = bridge
        .register_plugin_extension(
            mismatched,
            ExtensionPolicy {
                project: None,
                // 目录仍指向原 root，模拟后写者用别的目录复用同 ID。
                root: root.clone(),
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(error.kind, SidecarErrorKind::InvalidRequest));
    // 后写者的失败回滚不能清掉先写者的登记。
    assert!(bridge.has_registered_plugins());
    assert_eq!(
        bridge.plugin_root("plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts"),
        Some(root)
    );
}

#[tokio::test]
async fn ut_cleanup_does_not_start_unit() {
    let (_directory, root, entry) = plugin_root();
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    let bridge = SidecarBridge::new(ext_policy(), transport.clone());
    bridge
        .register_plugin_extension(
            ext_request(
                "plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts",
                &entry,
                &root,
            ),
            ExtensionPolicy {
                project: None,
                root: root.clone(),
            },
        )
        .await
        .unwrap();

    bridge
        .unregister_plugin_extension("plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts")
        .await
        .unwrap();

    assert!(!bridge.has_registered_plugins());
    assert_eq!(transport.starts.load(Ordering::SeqCst), 0);
    assert!(transport.sent().await.is_empty());
}

#[tokio::test]
async fn ut_failed_unload_keeps_state_for_retry() {
    let (_directory, root, entry) = plugin_root();
    let fail = Arc::new(AtomicBool::new(true));
    let transport = MockTransport::new(unload_error_handler(Arc::clone(&fail)));
    let bridge = SidecarBridge::start(ext_policy(), transport.clone())
        .await
        .unwrap();
    let plugin_id = "plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts";
    bridge
        .register_plugin_extension(
            ext_request(plugin_id, &entry, &root),
            ExtensionPolicy {
                project: None,
                root: root.clone(),
            },
        )
        .await
        .unwrap();

    assert!(bridge.unregister_plugin_extension(plugin_id).await.is_err());
    assert!(bridge.has_registered_plugins());
    assert_eq!(bridge.plugin_root(plugin_id), Some(root.clone()));

    fail.store(false, Ordering::SeqCst);
    bridge.unregister_plugin_extension(plugin_id).await.unwrap();
    assert!(!bridge.has_registered_plugins());
    assert_eq!(bridge.plugin_root(plugin_id), None);
}

#[tokio::test]
async fn ut_unload_not_loaded_is_idempotent_success() {
    let (_directory, root, entry) = plugin_root();
    // 单元侧已经卸载：plugin/unload 回 "not loaded"。
    let handler: FrameHandler = Box::new(move |line: &str| {
        let frame: Value = serde_json::from_str(line).expect("test transport frame");
        let Some(id) = frame["id"].as_u64() else {
            return Vec::new();
        };
        match frame["method"].as_str() {
            Some("unit/initialize") => vec![initialize_response(id)],
            Some("plugin/load") => {
                let plugin_id = &frame["params"]["pluginId"];
                vec![
                    json!({
                        "jsonrpc": "2.0",
                        "method": "manifest/report",
                        "params": {
                            "pluginId": plugin_id,
                            "hooks": [],
                            "tools": [],
                            "commands": [],
                            "subscriptions": []
                        }
                    })
                    .to_string(),
                    json!({
                        "jsonrpc": "2.0", "id": id,
                        "result": {"pluginId": plugin_id, "loadSeq": 1}
                    })
                    .to_string(),
                ]
            }
            Some("plugin/unload") => vec![
                json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": {
                        "code": -32000,
                        "message": "plugin is not loaded",
                        "data": {"code": "plugin.failed"}
                    }
                })
                .to_string(),
            ],
            Some("unit/shutdown") => {
                vec![json!({"jsonrpc": "2.0", "id": id, "result": {}}).to_string()]
            }
            _ => Vec::new(),
        }
    });
    let transport = MockTransport::new(handler);
    let bridge = SidecarBridge::start(ext_policy(), transport.clone())
        .await
        .unwrap();
    let plugin_id = "plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts";
    bridge
        .register_plugin_extension(
            ext_request(plugin_id, &entry, &root),
            ExtensionPolicy {
                project: None,
                root: root.clone(),
            },
        )
        .await
        .unwrap();

    // 单元侧已卸载（例如上次卸载请求超时），重试按幂等成功处理。
    bridge.unregister_plugin_extension(plugin_id).await.unwrap();
    assert!(!bridge.has_registered_plugins());
    assert_eq!(bridge.plugin_root(plugin_id), None);
}

#[tokio::test]
async fn ut_failed_register_keeps_state_for_retry() {
    let (_directory, root, entry) = plugin_root();
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    let bridge = SidecarBridge::new(ext_policy(), transport.clone());
    // 入口在登记前被删除：校验失败，策略回滚。
    std::fs::remove_file(&entry).unwrap();
    let error = bridge
        .register_plugin_extension(
            ext_request(
                "plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts",
                &entry,
                &root,
            ),
            ExtensionPolicy {
                project: None,
                root: root.clone(),
            },
        )
        .await
        .unwrap_err();
    assert!(!bridge.has_registered_plugins());
    assert_eq!(
        bridge.plugin_root("plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts"),
        None
    );
    assert!(error.detail.is_some());
}

#[tokio::test]
async fn ut_project_extensions_are_session_scoped() {
    let (directory, root, entry) = plugin_root();
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    // 旧版 session requirement 拒绝全部会话；插件扩展只按自己的策略判断。
    let bridge = scoped(transport, false);
    let plugin_id = "plugin-extension:demo@team:1.0.0:project:abc:extensions/a.ts";
    bridge
        .register_plugin_extension(
            ext_request(plugin_id, &entry, &root),
            ExtensionPolicy {
                project: Some(root.clone()),
                root: root.clone(),
            },
        )
        .await
        .unwrap();
    let inside = root.join("a");
    let outside = directory.path().join("other");
    std::fs::create_dir_all(&inside).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    bridge.record_session_cwd("inside", &inside);
    bridge.record_session_cwd("outside", &outside);

    assert!(bridge.allows_plugin_for_session(plugin_id, "inside"));
    assert!(!bridge.allows_plugin_for_session(plugin_id, "outside"));
}

#[tokio::test]
async fn ut_user_extensions_are_visible_to_all_sessions() {
    let (_directory, root, entry) = plugin_root();
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    let bridge = scoped(transport, false);
    let plugin_id = "plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts";
    bridge
        .register_plugin_extension(
            ext_request(plugin_id, &entry, &root),
            ExtensionPolicy {
                project: None,
                root: root.clone(),
            },
        )
        .await
        .unwrap();
    bridge.record_session_cwd("s-1", &root);
    assert!(bridge.allows_plugin_for_session(plugin_id, "s-1"));
    // 用户级扩展对全部具体会话可见；cwd 未知时放行，工具执行回退插件根目录。
    assert!(bridge.allows_plugin_for_session(plugin_id, "unknown"));
    assert!(!bridge.allows_plugin_for_session(plugin_id, ""));
}

#[tokio::test]
async fn ut_unknown_session_cwd_is_denied() {
    let (_directory, root, entry) = plugin_root();
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    let bridge = SidecarBridge::new(ext_policy(), transport);
    let plugin_id = "plugin-extension:demo@team:1.0.0:project:abc:extensions/a.ts";
    bridge
        .register_plugin_extension(
            ext_request(plugin_id, &entry, &root),
            ExtensionPolicy {
                project: Some(root.clone()),
                root: root.clone(),
            },
        )
        .await
        .unwrap();
    assert!(!bridge.allows_plugin_for_session(plugin_id, "no-cwd"));
}

#[tokio::test]
async fn ut_delayed_session_cwd_is_re_evaluated() {
    let (_directory, root, entry) = plugin_root();
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    let bridge = scoped(transport, false);
    let plugin_id = "plugin-extension:demo@team:1.0.0:project:abc:extensions/a.ts";
    bridge
        .register_plugin_extension(
            ext_request(plugin_id, &entry, &root),
            ExtensionPolicy {
                project: Some(root.clone()),
                root: root.clone(),
            },
        )
        .await
        .unwrap();
    assert!(!bridge.allows_plugin_for_session(plugin_id, "late"));
    let inside = root.join("late");
    std::fs::create_dir_all(&inside).unwrap();
    bridge.record_session_cwd("late", &inside);
    assert!(bridge.allows_plugin_for_session(plugin_id, "late"));
}

#[tokio::test]
async fn ut_restored_session_cwd_is_recorded() {
    let (_directory, root, entry) = plugin_root();
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    let bridge = SidecarBridge::new(ext_policy(), transport);
    let plugin_id = "plugin-extension:demo@team:1.0.0:project:abc:extensions/a.ts";
    bridge
        .register_plugin_extension(
            ext_request(plugin_id, &entry, &root),
            ExtensionPolicy {
                project: Some(root.clone()),
                root: root.clone(),
            },
        )
        .await
        .unwrap();
    let restored = root.join("restored");
    std::fs::create_dir_all(&restored).unwrap();
    bridge.record_session_cwd("restored", &restored);
    assert!(bridge.allows_plugin_for_session(plugin_id, "restored"));
    assert_eq!(bridge.session_cwd("restored"), Some(canonical(&restored)));
}

#[tokio::test]
async fn ut_session_cwd_outside_workspace_is_recorded() {
    let (directory, root, entry) = plugin_root();
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    let bridge = SidecarBridge::new(ext_policy(), transport);
    let plugin_id = "plugin-extension:demo@team:1.0.0:project:abc:extensions/a.ts";
    bridge
        .register_plugin_extension(
            ext_request(plugin_id, &entry, &root),
            ExtensionPolicy {
                project: Some(directory.path().to_path_buf()),
                root: root.clone(),
            },
        )
        .await
        .unwrap();
    // 进程 workspace 是 `test-workspace`；会话 cwd 在它之外也要记录并参与判断。
    bridge.record_session_cwd("far", directory.path());
    assert!(bridge.allows_plugin_for_session(plugin_id, "far"));
}

#[tokio::test]
async fn ut_session_scoped_project_session_opens() {
    let (directory, root, entry) = plugin_root();
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    let bridge = scoped(transport, false);
    bridge
        .register_plugin_extension(
            ext_request(
                "plugin-extension:demo@team:1.0.0:project:abc:extensions/a.ts",
                &entry,
                &root,
            ),
            ExtensionPolicy {
                project: Some(root.clone()),
                root: root.clone(),
            },
        )
        .await
        .unwrap();
    bridge.record_session_cwd("s-1", &root);
    assert!(bridge.session_opened("s-1").await);
    bridge.record_session_cwd("s-2", &directory.path().join("elsewhere"));
    assert!(!bridge.session_opened("s-2").await);
}

#[tokio::test]
async fn ut_session_scoped_tools_are_registered() {
    let (_directory, root, entry) = plugin_root();
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    let bridge = scoped(transport, false);
    bridge
        .register_plugin_extension(
            ext_request(
                "plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts",
                &entry,
                &root,
            ),
            ExtensionPolicy {
                project: None,
                root: root.clone(),
            },
        )
        .await
        .unwrap();
    bridge.ensure_ready().await.unwrap();
    let tools = bridge.registered_tools().await;
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].tool.name, "lookup");
    // 登记是进程级的：换一个会话读取，目录不变。
    bridge.record_session_cwd("s-2", &root);
    assert_eq!(bridge.registered_tools().await.len(), 1);
}

#[tokio::test]
async fn ut_tool_execution_is_denied_outside_project() {
    let (directory, root, entry) = plugin_root();
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    let bridge = scoped(transport, false);
    let plugin_id = "plugin-extension:demo@team:1.0.0:project:abc:extensions/a.ts";
    bridge
        .register_plugin_extension(
            ext_request(plugin_id, &entry, &root),
            ExtensionPolicy {
                project: Some(root.clone()),
                root: root.clone(),
            },
        )
        .await
        .unwrap();
    let outside = directory.path().join("other");
    std::fs::create_dir_all(&outside).unwrap();
    bridge.record_session_cwd("outside", &outside);

    let error = bridge
        .execute_tool(ToolExecuteRequest {
            plugin_id: plugin_id.to_owned(),
            tool: "lookup".to_owned(),
            args: serde_json::Map::new(),
            context: ToolContext {
                session_id: "outside".to_owned(),
                call_id: "c-1".to_owned(),
                directory: outside.to_string_lossy().into_owned(),
                worktree: outside.to_string_lossy().into_owned(),
            },
            budget_ms: 100,
        })
        .await
        .unwrap_err();
    assert_eq!(
        error.detail.as_deref(),
        Some("extension outside session scope")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn replaced_entry_symlink_is_rejected_on_load() {
    let (_directory, root, entry) = plugin_root();
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    let bridge = SidecarBridge::new(ext_policy(), transport.clone());
    let plugin_id = "plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts";
    let request = ext_request(plugin_id, &entry, &root);
    bridge
        .register_plugin_extension(
            request.clone(),
            ExtensionPolicy {
                project: None,
                root: root.clone(),
            },
        )
        .await
        .unwrap();

    // 注册后把入口换成指向插件根目录外的符号链接。
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("outside.ts");
    std::fs::write(&target, "export {}\n").unwrap();
    std::fs::remove_file(&entry).unwrap();
    std::os::unix::fs::symlink(&target, &entry).unwrap();

    let error = bridge.load_plugin(request).await.unwrap_err();
    assert!(
        error
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("entry")),
        "{error:?}"
    );
}

/// 记录是否被调用的服务路由器。
struct RecordingRouter(Arc<AtomicBool>);

#[async_trait]
impl SidecarServiceRouter for RecordingRouter {
    async fn call(&self, _call: ServiceCall) -> Result<Value, ServiceErrorBody> {
        self.0.store(true, Ordering::SeqCst);
        Ok(json!({"queued": true}))
    }
}

fn service_call_for(plugin_id: &str, session: &str, call_id: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "method": "service/call",
        "params": {
            "pluginId": plugin_id,
            "service": "sdk",
            "method": "promptAsync",
            "args": {"sessionID": session, "prompt": "hello"},
            "ctx": {"sessionID": session},
            "serviceSeq": 1,
            "callId": call_id
        }
    })
    .to_string()
}

#[tokio::test]
async fn ut_service_call_is_denied_outside_project() {
    let (directory, root, entry) = plugin_root();
    let transport = MockTransport::new(acking(unload_error_handler(Arc::new(AtomicBool::new(
        false,
    )))));
    let bridge = scoped(transport.clone(), false);
    let plugin_id = "plugin-extension:demo@team:1.0.0:project:abc:extensions/a.ts";
    bridge
        .register_plugin_extension(
            ext_request(plugin_id, &entry, &root),
            ExtensionPolicy {
                project: Some(root.clone()),
                root: root.clone(),
            },
        )
        .await
        .unwrap();
    bridge.ensure_ready().await.unwrap();
    let called = Arc::new(AtomicBool::new(false));
    bridge
        .set_service_router(Arc::new(RecordingRouter(Arc::clone(&called))))
        .await;
    let outside = directory.path().join("other");
    std::fs::create_dir_all(&outside).unwrap();
    bridge.record_session_cwd("outside", &outside);

    transport
        .queue(service_call_for(plugin_id, "outside", "c-out"))
        .await;
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while service_results(&transport.sent().await).is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "the service call must be answered"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    assert!(
        !called.load(Ordering::SeqCst),
        "项目外会话的 service/call 不得到达路由器"
    );
    let results = service_results(&transport.sent().await);
    assert!(
        results.iter().any(|result| result["ok"] == false),
        "{results:?}"
    );
}

#[tokio::test]
async fn ut_policy_gates_events_and_sdk_without_session_filter() {
    let (directory, root, entry) = plugin_root();
    let transport = MockTransport::new(acking(unload_error_handler(Arc::new(AtomicBool::new(
        false,
    )))));
    // 没有旧版 session requirement：桥接以 `sessions = None` 建立，项目级插件扩展
    // 仍必须按会话策略过滤事件与 SDK 回调。
    let bridge = SidecarBridge::new(ext_policy(), transport.clone());
    let plugin_id = "plugin-extension:demo@team:1.0.0:project:abc:extensions/a.ts";
    bridge
        .register_plugin_extension(
            ext_request(plugin_id, &entry, &root),
            ExtensionPolicy {
                project: Some(root.clone()),
                root: root.clone(),
            },
        )
        .await
        .unwrap();
    bridge.ensure_ready().await.unwrap();
    let outside = directory.path().join("other");
    std::fs::create_dir_all(&outside).unwrap();
    bridge.record_session_cwd("outside", &outside);
    let before = transport.sent().await.len();

    bridge
        .notify_event(EventNotify {
            plugin_ids: Some(vec![plugin_id.to_owned()]),
            payload: Some(object(json!({"sessionID": "outside"}))),
            ..created_event()
        })
        .await
        .unwrap();
    assert_eq!(
        transport.sent().await.len(),
        before,
        "项目外会话不应收到事件"
    );

    let response = bridge
        .invoke(HookInvokeRequest {
            batch: vec![plugin_id.to_owned()],
            ctx: HookContext {
                session_id: "outside".to_owned(),
                ..hook_request().ctx
            },
            ..hook_request()
        })
        .await
        .unwrap();
    assert!(response.plugins.is_empty(), "项目外会话的 SDK 回调应被拒绝");
}

#[tokio::test]
async fn ut_empty_registry_does_not_start_unit() {
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    let bridge = SidecarBridge::new_scoped(
        ext_policy(),
        transport.clone(),
        Some(Arc::new(|_: &str, _: &str| true)),
    );
    assert!(!bridge.session_opened("s-1").await);
    assert_eq!(transport.starts.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn ut_empty_registry_drops_events() {
    let transport = MockTransport::new(acking(unload_error_handler(Arc::new(AtomicBool::new(
        false,
    )))));
    let bridge = SidecarBridge::new(ext_policy(), transport.clone());
    bridge.notify_event(created_event()).await.unwrap();
    assert!(transport.sent().await.is_empty());
    assert_eq!(transport.starts.load(Ordering::SeqCst), 0);
    assert_eq!(bridge.pending_event_count().await, 0);
}

#[tokio::test]
async fn ut_set_active_none_keeps_session_cwd() {
    let (_directory, root, entry) = plugin_root();
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    let bridge = SidecarBridge::new(ext_policy(), transport);
    let plugin_id = "plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts";
    bridge
        .register_plugin_extension(
            ext_request(plugin_id, &entry, &root),
            ExtensionPolicy {
                project: None,
                root: root.clone(),
            },
        )
        .await
        .unwrap();
    bridge
        .set_extension_active(Some(
            codeagent_compatibility_plugin_host_manager::ActiveSession {
                session_id: "s-1".to_owned(),
                cwd: root.to_string_lossy().into_owned(),
            },
        ))
        .await
        .unwrap();
    assert!(bridge.allows_plugin_for_session(plugin_id, "s-1"));
    bridge.set_extension_active(None).await.unwrap();
    assert!(bridge.allows_plugin_for_session(plugin_id, "s-1"));
    assert_eq!(bridge.session_cwd("s-1"), Some(canonical(&root)));
}

#[tokio::test]
async fn ut_tool_registration_is_not_session_scoped() {
    let (_directory, root, entry) = plugin_root();
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    let bridge = scoped(transport, false);
    bridge
        .register_plugin_extension(
            ext_request(
                "plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts",
                &entry,
                &root,
            ),
            ExtensionPolicy {
                project: None,
                root: root.clone(),
            },
        )
        .await
        .unwrap();
    bridge.ensure_ready().await.unwrap();
    bridge.record_session_cwd("a", &root);
    let first = bridge.registered_tools().await;
    bridge.record_session_cwd("b", &root);
    let second = bridge.registered_tools().await;
    assert_eq!(first.len(), second.len());
    assert_eq!(first.len(), 1);
}

#[tokio::test]
async fn ut_unregister_refreshes_tool_catalog() {
    let (_directory, root, entry) = plugin_root();
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    let bridge = scoped(transport, false);
    let plugin_id = "plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts";
    bridge
        .register_plugin_extension(
            ext_request(plugin_id, &entry, &root),
            ExtensionPolicy {
                project: None,
                root: root.clone(),
            },
        )
        .await
        .unwrap();
    bridge.ensure_ready().await.unwrap();
    assert_eq!(bridge.registered_tools().await.len(), 1);
    bridge.unregister_plugin_extension(plugin_id).await.unwrap();
    assert!(bridge.registered_tools().await.is_empty());
}

#[tokio::test]
async fn ut_security_plugin_base_id_marks_extensions() {
    let (_directory, root, entry) = plugin_root();
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    let mut policy = ext_policy();
    policy.security_plugin_ids.insert("demo@team".to_owned());
    let bridge = SidecarBridge::new(policy, transport);
    let plugin_id = "plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts";
    bridge
        .register_plugin_extension(
            ext_request(plugin_id, &entry, &root),
            ExtensionPolicy {
                project: None,
                root: root.clone(),
            },
        )
        .await
        .unwrap();

    assert!(bridge.is_security_plugin(plugin_id));
    bridge.record_session_cwd("s-1", &root);
    assert!(
        bridge.has_security_plugins_without_manifest_for_session(
            "s-1",
            HookAudience::PluginExtensions
        )
    );
    bridge.unregister_plugin_extension(plugin_id).await.unwrap();
    assert!(!bridge.is_security_plugin(plugin_id));
}

#[tokio::test]
async fn ut_cold_start_reloads_plugin_extensions_in_order() {
    let (_directory, root, entry) = plugin_root();
    let second = root.join("extensions/b.ts");
    std::fs::write(&second, "export {}\n").unwrap();
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    let bridge = SidecarBridge::new(ext_policy(), transport.clone());
    bridge
        .register_plugin_extension(
            ext_request(
                "plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts",
                &entry,
                &root,
            ),
            ExtensionPolicy {
                project: None,
                root: root.clone(),
            },
        )
        .await
        .unwrap();
    bridge
        .register_plugin_extension(
            ext_request(
                "plugin-extension:demo@team:1.0.0:user:abc:extensions/b.ts",
                &second,
                &root,
            ),
            ExtensionPolicy {
                project: None,
                root: root.clone(),
            },
        )
        .await
        .unwrap();

    bridge.ensure_ready().await.unwrap();
    let sent = transport.sent().await;
    let loads = sent_with(&sent, "plugin/load");
    assert_eq!(loads.len(), 2);
    assert_eq!(
        loads[0]["params"]["pluginId"],
        "plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts"
    );
    assert_eq!(
        loads[1]["params"]["pluginId"],
        "plugin-extension:demo@team:1.0.0:user:abc:extensions/b.ts"
    );
    assert_eq!(
        bridge.plugin_root("plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts"),
        Some(root.clone())
    );
}

#[tokio::test]
async fn ut_legacy_extensions_are_unchanged() {
    let (directory, root, entry) = plugin_root();
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    let bridge = SidecarBridge::start(policy(), transport.clone())
        .await
        .unwrap();
    bridge.load_plugin(load_request()).await.unwrap();
    // 同名文件的插件扩展与旧扩展共存：旧 ID、grant 与装载顺序都不变。
    let plugin_id = "plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts";
    bridge
        .register_plugin_extension(
            ext_request(plugin_id, &entry, &root),
            ExtensionPolicy {
                project: None,
                root: root.clone(),
            },
        )
        .await
        .unwrap();

    let sent = transport.sent().await;
    let loads = sent_with(&sent, "plugin/load");
    assert_eq!(loads.len(), 2);
    assert_eq!(loads[0]["params"]["pluginId"], "demo");
    assert_eq!(loads[0]["params"]["grants"][0]["grantId"], "g-1");
    assert_eq!(loads[0]["params"]["grants"][0]["sessionIds"][0], "s-1");
    assert_eq!(loads[1]["params"]["pluginId"], plugin_id);
    assert_eq!(
        loads[1]["params"]["grants"][0]["grantId"],
        "plugin-extension-sdk"
    );
    assert_eq!(
        bridge.snapshot().await.plugins,
        vec!["demo".to_owned(), plugin_id.to_owned()]
    );
    // 实际装载结果：旧扩展与插件扩展的工具都在目录里，证明两者都装载成功。
    let tools = bridge.tools().await;
    assert!(
        tools
            .iter()
            .any(|tool| tool.plugin_id == "demo" && tool.tool.name == "lookup"),
        "{tools:?}"
    );
    assert!(
        tools
            .iter()
            .any(|tool| tool.plugin_id == plugin_id && tool.tool.name == "lookup"),
        "{tools:?}"
    );
    assert!(!bridge.is_security_plugin("demo"));
    let _ = directory;
}

#[tokio::test]
async fn ut_replaced_entry_is_rejected_on_load() {
    let (_directory, root, entry) = plugin_root();
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    let bridge = SidecarBridge::new(ext_policy(), transport.clone());
    let plugin_id = "plugin-extension:demo@team:1.0.0:user:abc:extensions/a.ts";
    let request = ext_request(plugin_id, &entry, &root);
    bridge
        .register_plugin_extension(
            request.clone(),
            ExtensionPolicy {
                project: None,
                root: root.clone(),
            },
        )
        .await
        .unwrap();

    // 注册后入口被替换成目录：下一次装载在 check_entry 阶段拒绝。
    std::fs::remove_file(&entry).unwrap();
    std::fs::create_dir(&entry).unwrap();

    let error = bridge.load_plugin(request).await.unwrap_err();
    assert!(
        error
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("entry")),
        "{error:?}"
    );
    assert!(transport.sent().await.is_empty());
}

#[tokio::test]
async fn ut_tool_catalog_is_process_global() {
    let (directory, root, entry) = plugin_root();
    let transport = MockTransport::new(unload_error_handler(Arc::new(AtomicBool::new(false))));
    let bridge = scoped(transport.clone(), false);
    let plugin_id = "plugin-extension:demo@team:1.0.0:project:abc:extensions/a.ts";
    bridge
        .register_plugin_extension(
            ext_request(plugin_id, &entry, &root),
            ExtensionPolicy {
                project: Some(root.clone()),
                root: root.clone(),
            },
        )
        .await
        .unwrap();
    bridge.ensure_ready().await.unwrap();

    // 工具目录进程级可见，即使当前没有任何项目内会话。
    let tools = bridge.registered_tools().await;
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].plugin_id, plugin_id);

    let outside = directory.path().join("other");
    std::fs::create_dir_all(&outside).unwrap();
    bridge.record_session_cwd("outside", &outside);
    let error = bridge
        .execute_tool(ToolExecuteRequest {
            plugin_id: plugin_id.to_owned(),
            tool: "lookup".to_owned(),
            args: serde_json::Map::new(),
            context: ToolContext {
                session_id: "outside".to_owned(),
                call_id: "c-1".to_owned(),
                directory: outside.to_string_lossy().into_owned(),
                worktree: outside.to_string_lossy().into_owned(),
            },
            budget_ms: 100,
        })
        .await
        .unwrap_err();
    assert_eq!(
        error.detail.as_deref(),
        Some("extension outside session scope")
    );
}
