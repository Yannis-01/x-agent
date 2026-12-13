//! Sidecar runtime, JSON-RPC dispatch, lifecycle and restart handling.

use crate::protocol::*;
use crate::registry::PluginRegistry;
use crate::service::{SidecarServiceRouter, validate_grant};
use crate::transport::SidecarTransport;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, RwLock, oneshot};
use tokio::time::timeout;

const MAX_EVENT_BUFFER: usize = 4096;
const MAX_SERVICE_INFLIGHT: usize = 64;
const MAX_RESTART_BACKOFF: Duration = Duration::from_secs(8);

type PendingMap = HashMap<u64, oneshot::Sender<JsonRpcFrame>>;
type ServicePendingMap = HashMap<String, ServiceCall>;
type ServiceCallIdMap = HashMap<String, String>;

#[derive(Debug, Clone)]
pub struct SidecarPolicy {
    pub node_path: Arc<str>,
    pub runtime_entry: Arc<str>,
    pub workspace: Arc<str>,
    pub init_timeout: Duration,
    pub request_timeout: Duration,
    pub shutdown_timeout: Duration,
    pub max_inflight: usize,
    pub max_frame_bytes: usize,
    pub allowed_entries: Vec<Arc<str>>,
    pub restart_attempts: usize,
    pub restart_backoff: Duration,
}

impl SidecarPolicy {
    pub fn new(node_path: &str, runtime_entry: &str, workspace: &str) -> Self {
        Self {
            node_path: Arc::from(node_path),
            runtime_entry: Arc::from(runtime_entry),
            workspace: Arc::from(workspace),
            init_timeout: Duration::from_secs(30),
            request_timeout: Duration::from_secs(30),
            shutdown_timeout: Duration::from_secs(5),
            max_inflight: 64,
            max_frame_bytes: MAX_FRAME_BYTES,
            allowed_entries: Vec::new(),
            restart_attempts: 3,
            restart_backoff: Duration::from_secs(1),
        }
    }
}

/// An optional host-owned filter for all traffic crossing a session boundary.
pub type SessionFilter = dyn Fn(&str, &str) -> bool + Send + Sync;

struct RuntimeShared {
    sessions: Option<Arc<SessionFilter>>,
    policy: SidecarPolicy,
    transport: Arc<dyn SidecarTransport>,
    state: RwLock<SidecarState>,
    registry: Mutex<PluginRegistry>,
    pending: Mutex<PendingMap>,
    call_pending: Mutex<HashMap<String, u64>>,
    service_pending: Mutex<ServicePendingMap>,
    service_call_ids: Mutex<ServiceCallIdMap>,
    service_router: RwLock<Option<Arc<dyn SidecarServiceRouter>>>,
    load_requests: Mutex<Vec<PluginLoadRequest>>,
    event_buffer: Mutex<VecDeque<EventNotify>>,
    last_event_id: Mutex<Option<String>>,
    next_id: Mutex<u64>,
}

impl RuntimeShared {
    fn allows(&self, plugin: &str, session: &str) -> bool {
        self.sessions
            .as_ref()
            .is_none_or(|check| !session.is_empty() && check(plugin, session))
    }

    fn allows_event(&self, plugin: &str, event: &EventNotify) -> bool {
        self.sessions.is_none()
            || event
                .payload
                .as_ref()
                .and_then(|payload| payload.get("sessionID")?.as_str())
                .is_some_and(|session| self.allows(plugin, session))
    }

    async fn take_pending(&self, id: u64) -> Option<oneshot::Sender<JsonRpcFrame>> {
        self.pending.lock().await.remove(&id)
    }

    async fn fail_pending(&self, mut error: SidecarError) {
        let mut pending = self.pending.lock().await;
        let call_pending = self.call_pending.lock().await;
        let ids: Vec<u64> = pending.keys().copied().collect();
        let json_error = error.json_rpc();
        for id in ids {
            if let Some(sender) = pending.remove(&id)
                && sender
                    .send(JsonRpcFrame {
                        jsonrpc: "2.0".to_owned(),
                        id: Some(id),
                        method: String::new(),
                        params: None,
                        result: None,
                        error: Some(json_error.clone()),
                    })
                    .is_err()
            {}
        }
        drop(call_pending);
        self.call_pending.lock().await.clear();
    }

    async fn send_notification<T: serde::Serialize>(
        &self,
        method: &str,
        params: &T,
    ) -> Result<(), SidecarError> {
        self.send_raw(method, None, params).await
    }

    async fn send_raw<T: serde::Serialize>(
        &self,
        method: &str,
        id: Option<u64>,
        params: &T,
    ) -> Result<(), SidecarError> {
        let params_value = serde_json::to_value(params).map_err(|error| {
            SidecarError::kind(SidecarErrorKind::Internal).with_detail(error.to_string())
        })?;
        let params = if params_value.is_null() {
            None
        } else {
            Some(params_value)
        };
        let frame = JsonRpcFrame {
            jsonrpc: "2.0".to_owned(),
            id,
            method: method.to_owned(),
            params,
            result: None,
            error: None,
        };
        let line = serde_json::to_string(&frame).map_err(|error| {
            SidecarError::kind(SidecarErrorKind::Internal).with_detail(error.to_string())
        })?;
        if line.len().saturating_add(1) > self.policy.max_frame_bytes {
            return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                .with_detail("frame exceeds maximum size"));
        }
        self.transport.send(&line).await
    }
}

pub struct SidecarBridge {
    shared: Arc<RuntimeShared>,
}

impl Clone for SidecarBridge {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl SidecarBridge {
    pub async fn start(
        policy: SidecarPolicy,
        transport: Arc<dyn SidecarTransport>,
    ) -> Result<Self, SidecarError> {
        Self::start_scoped(policy, transport, None).await
    }

    pub async fn start_scoped(
        policy: SidecarPolicy,
        transport: Arc<dyn SidecarTransport>,
        sessions: Option<Arc<SessionFilter>>,
    ) -> Result<Self, SidecarError> {
        transport.connect().await?;
        let shared = Arc::new(RuntimeShared {
            sessions,
            state: RwLock::new(SidecarState::Starting),
            registry: Mutex::new(PluginRegistry::default()),
            pending: Mutex::new(HashMap::new()),
            call_pending: Mutex::new(HashMap::new()),
            service_pending: Mutex::new(HashMap::new()),
            service_call_ids: Mutex::new(HashMap::new()),
            service_router: RwLock::new(None),
            load_requests: Mutex::new(Vec::new()),
            event_buffer: Mutex::new(VecDeque::new()),
            last_event_id: Mutex::new(None),
            next_id: Mutex::new(1),
            policy,
            transport,
        });
        tokio::spawn(reader_loop(Arc::clone(&shared)));
        let bridge = SidecarBridge { shared };
        if let Err(error) = bridge.initialize().await {
            let _ = bridge.shared.transport.shutdown().await;
            return Err(error);
        }
        *bridge.shared.state.write().await = SidecarState::Ready;
        Ok(bridge)
    }

    pub async fn set_service_router(&self, router: Arc<dyn SidecarServiceRouter>) {
        *self.shared.service_router.write().await = Some(router);
    }

    pub async fn snapshot(&self) -> SidecarSnapshot {
        SidecarSnapshot {
            state: *self.shared.state.read().await,
            plugins: self.shared.registry.lock().await.plugin_ids(),
            inflight: self.shared.pending.lock().await.len(),
            last_event_id: self.shared.last_event_id.lock().await.clone(),
        }
    }

    pub fn is_session_scoped(&self) -> bool {
        self.shared.sessions.is_some()
    }

    pub async fn tools(&self) -> Vec<crate::protocol::PluginTool> {
        // The caller publishes this catalog at process scope. Never publish private tools there.
        if self.shared.sessions.is_some() {
            return Vec::new();
        }
        let registry = self.shared.registry.lock().await;
        registry
            .sorted()
            .into_iter()
            .flat_map(|plugin| {
                plugin.tools.iter().map(|tool| crate::protocol::PluginTool {
                    plugin_id: plugin.plugin_id.clone(),
                    tool: tool.clone(),
                })
            })
            .collect()
    }

    pub async fn load_plugin(
        &self,
        mut request: PluginLoadRequest,
    ) -> Result<PluginLoadResponse, SidecarError> {
        if !self.shared.policy.allowed_entries.is_empty()
            && !self
                .shared
                .policy
                .allowed_entries
                .iter()
                .any(|entry| entry.as_ref() == request.entry.to_string_lossy().as_ref())
        {
            return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                .with_detail("plugin entry is not allowed"));
        }
        if self.is_session_scoped()
            && request.grants.iter().any(|grant| {
                grant
                    .session_ids
                    .iter()
                    .any(|id| id == "*" || !self.shared.allows(&request.plugin_id, id))
            })
        {
            return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                .with_detail("unscoped extension grant"));
        }
        let response: PluginLoadResponse = self
            .request(
                METHOD_PLUGIN_LOAD,
                &request,
                self.shared.policy.request_timeout,
                None,
            )
            .await?;
        if response.plugin_id != request.plugin_id {
            return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                .with_detail("plugin id mismatch"));
        }
        let grants = if self.is_session_scoped() {
            request.grants.clone()
        } else {
            std::mem::take(&mut request.grants)
        };
        if let Err(error) = self
            .shared
            .registry
            .lock()
            .await
            .set_grants(&request.plugin_id, grants)
        {
            return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest).with_detail(error));
        }
        self.shared.load_requests.lock().await.push(request);
        Ok(response)
    }

    pub async fn unload_plugin(&self, plugin_id: &str) -> Result<(), SidecarError> {
        let params = serde_json::json!({"pluginId": plugin_id});
        let _: Value = self
            .request(
                METHOD_PLUGIN_UNLOAD,
                &params,
                self.shared.policy.request_timeout,
                None,
            )
            .await?;
        self.shared
            .load_requests
            .lock()
            .await
            .retain(|request| request.plugin_id != plugin_id);
        let mut registry = self.shared.registry.lock().await;
        if registry.unload(plugin_id).is_err() {
            return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                .with_detail("plugin is not loaded"));
        }
        Ok(())
    }

    pub async fn invoke(
        &self,
        mut request: HookInvokeRequest,
    ) -> Result<HookInvokeResponse, SidecarError> {
        if self.shared.sessions.is_some() {
            request
                .batch
                .retain(|plugin| self.shared.allows(plugin, &request.ctx.session_id));
            if request.batch.is_empty() {
                return Ok(HookInvokeResponse {
                    plugins: Vec::new(),
                });
            }
        }
        if request.call_id.is_empty() {
            request.call_id = format!("hook-{}", self.next_request_id().await);
        }
        let timeout = Duration::from_millis(request.budget_ms.max(1));
        let mut response: HookInvokeResponse = self
            .request(
                METHOD_HOOK_INVOKE,
                &request,
                timeout,
                Some((request.call_id.clone(), AbortScope::Hook)),
            )
            .await?;
        if self.shared.sessions.is_some() {
            response.plugins.retain(|outcome| {
                request.batch.contains(&outcome.plugin_id)
                    && self
                        .shared
                        .allows(&outcome.plugin_id, &request.ctx.session_id)
            });
        }
        Ok(response)
    }

    pub async fn execute_tool(
        &self,
        request: ToolExecuteRequest,
    ) -> Result<ToolExecuteResponse, SidecarError> {
        if !self
            .shared
            .allows(&request.plugin_id, &request.context.session_id)
        {
            return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                .with_detail("extension outside session scope"));
        }
        let timeout = Duration::from_millis(request.budget_ms.max(1));
        self.request(
            METHOD_TOOL_EXECUTE,
            &request,
            timeout,
            Some((request.context.call_id.clone(), AbortScope::Tool)),
        )
        .await
    }

    pub async fn notify_event(&self, mut event: EventNotify) -> Result<(), SidecarError> {
        if self.shared.sessions.is_some() {
            let mut targets = event
                .plugin_ids
                .take()
                .unwrap_or(self.shared.registry.lock().await.plugin_ids());
            targets.retain(|plugin| self.shared.allows_event(plugin, &event));
            if targets.is_empty() {
                return Ok(());
            }
            event.plugin_ids = Some(targets);
        }
        event.replayed = false;
        event.truncated = truncate_oversized_fields(&mut event.payload);
        if event.truncated {
            let all_plugins = self.shared.registry.lock().await.plugin_ids();
            let targets = event.plugin_ids.clone().unwrap_or(all_plugins);
            for plugin_id in targets {
                let _ = self
                    .shared
                    .send_notification(
                        METHOD_EVENT_TRUNCATED,
                        &EventTruncated {
                            plugin_id,
                            cursor: event.id.clone(),
                            dropped_count: 0,
                            reason: "field.too.large".to_owned(),
                        },
                    )
                    .await;
            }
        }
        self.shared
            .send_notification(METHOD_EVENT_NOTIFY, &event)
            .await?;
        let mut buffer = self.shared.event_buffer.lock().await;
        if buffer.len() == MAX_EVENT_BUFFER {
            let dropped = buffer.pop_front();
            *self.shared.last_event_id.lock().await = Some(event.id.clone());
            if let Some(dropped) = dropped {
                let all_plugins = self.shared.registry.lock().await.plugin_ids();
                let mut targets = dropped.plugin_ids.clone().unwrap_or(all_plugins);
                targets.retain(|plugin| self.shared.allows_event(plugin, &dropped));
                for plugin_id in targets {
                    let _ = self
                        .shared
                        .send_notification(
                            METHOD_EVENT_TRUNCATED,
                            &EventTruncated {
                                plugin_id,
                                cursor: dropped.id.clone(),
                                dropped_count: 1,
                                reason: "queue.overflow".to_owned(),
                            },
                        )
                        .await;
                }
            }
        }
        buffer.push_back(event);
        Ok(())
    }

    pub async fn notify_truncated(&self, notification: EventTruncated) -> Result<(), SidecarError> {
        if self.shared.sessions.is_some() {
            // A stand-alone cursor has no trusted session identifier.
            return Ok(());
        }
        self.shared
            .send_notification(METHOD_EVENT_TRUNCATED, &notification)
            .await
    }

    pub async fn abort(&self, scope: AbortScope, call_id: &str) -> Result<(), SidecarError> {
        let params = AbortRequest {
            call_id: call_id.to_owned(),
            scope,
        };
        match scope {
            AbortScope::Hook | AbortScope::Tool => {
                let id = self.shared.call_pending.lock().await.remove(call_id);
                if let Some(id) = id
                    && let Some(sender) = self.shared.take_pending(id).await
                {
                    let _ = sender.send(JsonRpcFrame {
                        jsonrpc: "2.0".to_owned(),
                        id: Some(id),
                        method: String::new(),
                        params: None,
                        result: None,
                        error: Some(JsonRpcError {
                            code: -32004,
                            message: "stale".to_owned(),
                            data: Some(serde_json::json!({"reason": "frame.stale"})),
                        }),
                    });
                }
            }
            AbortScope::Sdk => {
                if let Some(service_seq) = self.shared.service_call_ids.lock().await.remove(call_id)
                    && let Some(call) = self
                        .shared
                        .service_pending
                        .lock()
                        .await
                        .remove(&service_seq)
                {
                    send_service_result(
                        &self.shared,
                        ServiceResult {
                            service_seq: call.service_seq,
                            ok: false,
                            value: None,
                            error: Some(ServiceErrorBody {
                                code: "frame.stale".to_owned(),
                                message: "SDK call aborted".to_owned(),
                                detail: None,
                            }),
                        },
                    )
                    .await;
                }
            }
        }
        self.shared
            .send_notification(METHOD_SIGNAL_ABORT, &params)
            .await
    }

    pub async fn shutdown(self) -> Result<(), SidecarError> {
        let params = serde_json::json!({});
        let _: Value = self
            .request(
                METHOD_SHUTDOWN,
                &params,
                self.shared.policy.shutdown_timeout,
                None,
            )
            .await?;
        self.shared.transport.shutdown().await?;
        *self.shared.state.write().await = SidecarState::Stopped;
        Ok(())
    }

    pub async fn restart(&self, _reason: RestartReason) -> Result<(), SidecarError> {
        *self.shared.state.write().await = SidecarState::Restarting;
        self.shared.transport.shutdown().await?;
        self.shared
            .fail_pending(SidecarError::kind(SidecarErrorKind::WorkerGone))
            .await;
        *self.shared.registry.lock().await = PluginRegistry::default();
        self.shared.service_pending.lock().await.clear();
        self.shared.service_call_ids.lock().await.clear();
        let mut backoff = self.shared.policy.restart_backoff;
        for attempt in 0..self.shared.policy.restart_attempts {
            tokio::time::sleep(backoff).await;
            match self.reconnect_and_reload().await {
                Ok(()) => {
                    *self.shared.state.write().await = SidecarState::Ready;
                    return Ok(());
                }
                Err(error) if attempt == self.shared.policy.restart_attempts - 1 => {
                    *self.shared.state.write().await = SidecarState::Degraded;
                    return Err(error);
                }
                Err(_) => {
                    backoff = backoff.saturating_mul(2).min(MAX_RESTART_BACKOFF);
                    continue;
                }
            }
        }
        *self.shared.state.write().await = SidecarState::Degraded;
        Err(SidecarError::kind(SidecarErrorKind::WorkerGone))
    }

    async fn reconnect_and_reload(&self) -> Result<(), SidecarError> {
        let cursors = self.shared.registry.lock().await.event_cursors();
        self.shared.transport.connect().await?;
        let result = self.reconnect_inner(cursors).await;
        if result.is_err() {
            let _ = self.shared.transport.shutdown().await;
        }
        result
    }

    async fn reconnect_inner(
        &self,
        cursors: HashMap<String, Option<String>>,
    ) -> Result<(), SidecarError> {
        tokio::spawn(reader_loop(Arc::clone(&self.shared)));
        self.initialize().await?;
        let requests = self.shared.load_requests.lock().await.clone();
        for mut request in requests {
            if self.is_session_scoped() {
                for grant in &mut request.grants {
                    grant
                        .session_ids
                        .retain(|sid| self.shared.allows(&request.plugin_id, sid));
                }
                if request
                    .grants
                    .iter()
                    .all(|grant| grant.session_ids.is_empty())
                {
                    continue;
                }
            }
            let response: PluginLoadResponse = self
                .request(
                    METHOD_PLUGIN_LOAD,
                    &request,
                    self.shared.policy.request_timeout,
                    None,
                )
                .await?;
            if response.plugin_id != request.plugin_id {
                return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                    .with_detail("plugin id mismatch"));
            }
            self.shared
                .registry
                .lock()
                .await
                .set_grants(&request.plugin_id, request.grants.clone())
                .map_err(|error| {
                    SidecarError::kind(SidecarErrorKind::InvalidRequest).with_detail(error)
                })?;
            if let Some(cursor) = cursors.get(&request.plugin_id) {
                self.shared
                    .registry
                    .lock()
                    .await
                    .restore_event_cursor(&request.plugin_id, cursor.clone());
            }
        }
        self.replay_events().await;
        Ok(())
    }

    async fn replay_events(&self) {
        let events = self.shared.event_buffer.lock().await.clone();
        for event in events {
            let targets = {
                let registry = self.shared.registry.lock().await;
                let candidates = event
                    .plugin_ids
                    .clone()
                    .unwrap_or_else(|| registry.plugin_ids());
                candidates
                    .into_iter()
                    .filter(|plugin_id| {
                        self.shared.allows_event(plugin_id, &event)
                            && registry.get(plugin_id).is_some_and(|plugin| {
                                replay_after_cursor(&event.id, &plugin.event_cursor)
                            })
                    })
                    .collect::<Vec<_>>()
            };
            if targets.is_empty() {
                continue;
            }
            let mut replayed = event;
            replayed.plugin_ids = Some(targets);
            replayed.replayed = true;
            let _ = self
                .shared
                .send_notification(METHOD_EVENT_NOTIFY, &replayed)
                .await;
        }
    }

    async fn initialize(&self) -> Result<(), SidecarError> {
        let params = InitializeParams {
            protocol_versions: vec![PROTOCOL_VERSION.to_owned()],
            ecosystem: "codeagent".to_owned(),
            debug: false,
            workspace: self.shared.policy.workspace.to_string().into(),
            adapters: vec![AdapterDeclaration {
                ecosystem: "codeagent".to_owned(),
                api: "codeagent-extension".to_owned(),
                baseline: "3.x".to_owned(),
                accepts: ">=3.0 <4.0".to_owned(),
            }],
        };
        let result: InitializeResult = self
            .request(
                METHOD_INITIALIZE,
                &params,
                self.shared.policy.init_timeout,
                None,
            )
            .await?;
        if result.protocol_version != PROTOCOL_VERSION {
            return Err(SidecarError::kind(SidecarErrorKind::ProtocolMismatch)
                .with_detail(format!("sidecar speaks {}", result.protocol_version)));
        }
        Ok(())
    }

    async fn next_request_id(&self) -> u64 {
        let mut next = self.shared.next_id.lock().await;
        let id = *next;
        *next = next.checked_add(1).unwrap_or(1);
        id
    }

    async fn request<TRequest: serde::Serialize, TResult: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        params: &TRequest,
        request_timeout: Duration,
        call_id: Option<(String, AbortScope)>,
    ) -> Result<TResult, SidecarError> {
        if *self.shared.state.read().await == SidecarState::Degraded {
            return Err(
                SidecarError::kind(SidecarErrorKind::WorkerGone).with_detail("sidecar is degraded")
            );
        }
        if self.shared.pending.lock().await.len() >= self.shared.policy.max_inflight {
            return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                .with_detail("too many inflight requests"));
        }
        let id = self.next_request_id().await;
        let (sender, receiver) = oneshot::channel();
        self.shared.pending.lock().await.insert(id, sender);
        let mut registered_call = None;
        if let Some((call_id, scope)) = call_id
            && matches!(scope, AbortScope::Hook | AbortScope::Tool)
        {
            self.shared
                .call_pending
                .lock()
                .await
                .insert(call_id.clone(), id);
            registered_call = Some((call_id.clone(), scope));
        }
        let send_result = self.shared.send_raw(method, Some(id), params).await;
        if let Err(error) = send_result {
            self.shared.take_pending(id).await;
            if let Some((call_id, scope)) = registered_call
                && matches!(scope, AbortScope::Hook | AbortScope::Tool)
            {
                self.shared.call_pending.lock().await.remove(&call_id);
            }
            return Err(error);
        }
        let frame = match timeout(request_timeout, receiver).await {
            Ok(Ok(frame)) => frame,
            Ok(Err(_)) => {
                self.shared.take_pending(id).await;
                if let Some((call_id, scope)) = registered_call
                    && matches!(scope, AbortScope::Hook | AbortScope::Tool)
                {
                    self.shared.call_pending.lock().await.remove(&call_id);
                }
                return Err(SidecarError::kind(SidecarErrorKind::WorkerGone));
            }
            Err(_) => {
                self.shared.take_pending(id).await;
                if let Some((call_id, scope)) = registered_call
                    && matches!(scope, AbortScope::Hook | AbortScope::Tool)
                {
                    self.shared.call_pending.lock().await.remove(&call_id);
                }
                return Err(SidecarError::kind(SidecarErrorKind::RequestTimeout)
                    .with_detail(format!("request {id} timed out")));
            }
        };
        if let Some((call_id, scope)) = registered_call
            && matches!(scope, AbortScope::Hook | AbortScope::Tool)
        {
            self.shared.call_pending.lock().await.remove(&call_id);
        }
        if let Some(error) = frame.error {
            return Err(SidecarError {
                kind: SidecarErrorKind::Internal,
                detail: Some(error.message.clone()),
                json_rpc: Some(error),
            });
        }
        let value = frame.result.unwrap_or(Value::Null);
        serde_json::from_value(value).map_err(|error| {
            SidecarError::kind(SidecarErrorKind::Internal).with_detail(error.to_string())
        })
    }
}

async fn reader_loop(shared: Arc<RuntimeShared>) {
    loop {
        match shared.transport.recv().await {
            Ok(Some(line)) => {
                if let Ok(frame) = serde_json::from_str::<JsonRpcFrame>(&line)
                    && let Err(error) = handle_frame(&shared, frame).await
                {
                    tracing_sidecar_error(&error);
                }
            }
            Ok(None) => {
                shared
                    .fail_pending(SidecarError::kind(SidecarErrorKind::WorkerGone))
                    .await;
                *shared.state.write().await = SidecarState::Stopped;
                let _ = shared.transport.shutdown().await;
                break;
            }
            Err(error) => {
                tracing_sidecar_error(&error);
                shared.fail_pending(error).await;
                *shared.state.write().await = SidecarState::Stopped;
                let _ = shared.transport.shutdown().await;
                break;
            }
        }
    }
}

fn tracing_sidecar_error(error: &SidecarError) {
    if let Some(detail) = &error.detail {
        eprintln!("sidecar-manager transport error: {detail}");
    }
}

async fn handle_frame(
    shared: &Arc<RuntimeShared>,
    frame: JsonRpcFrame,
) -> Result<(), SidecarError> {
    if frame.id.is_some() {
        if let Some(id) = frame.id
            && let Some(sender) = shared.take_pending(id).await
        {
            let _ = sender.send(frame);
            return Ok(());
        }
        return Ok(());
    }
    match frame.method.as_str() {
        METHOD_MANIFEST => {
            let params = frame
                .params
                .ok_or_else(|| SidecarError::kind(SidecarErrorKind::Internal))?;
            let report: ManifestReport = serde_json::from_value(params).map_err(|error| {
                SidecarError::kind(SidecarErrorKind::Internal).with_detail(error.to_string())
            })?;
            shared
                .registry
                .lock()
                .await
                .register(&report, Value::String(report.plugin_id.clone()))
                .map_err(|error| {
                    SidecarError::kind(SidecarErrorKind::InvalidRequest).with_detail(error)
                })?;
            Ok(())
        }
        METHOD_EVENT_ACK => {
            let params = frame
                .params
                .ok_or_else(|| SidecarError::kind(SidecarErrorKind::Internal))?;
            let ack: EventAck = serde_json::from_value(params).map_err(|error| {
                SidecarError::kind(SidecarErrorKind::Internal).with_detail(error.to_string())
            })?;
            shared
                .registry
                .lock()
                .await
                .acknowledge(&ack.plugin_id, ack.cursor)
                .map_err(|error| {
                    SidecarError::kind(SidecarErrorKind::InvalidRequest).with_detail(error)
                })?;
            Ok(())
        }
        METHOD_SERVICE_CALL => {
            let params = frame
                .params
                .ok_or_else(|| SidecarError::kind(SidecarErrorKind::Internal))?;
            let call: ServiceCall = serde_json::from_value(params).map_err(|error| {
                SidecarError::kind(SidecarErrorKind::Internal).with_detail(error.to_string())
            })?;
            tokio::spawn(handle_service_call(Arc::clone(shared), call));
            Ok(())
        }
        METHOD_CAPABILITY => Ok(()),
        METHOD_SIGNAL_ABORT => {
            let params = frame.params.ok_or_else(|| {
                SidecarError::kind(SidecarErrorKind::InvalidRequest)
                    .with_detail("signal/abort requires params")
            })?;
            let abort: AbortRequest = serde_json::from_value(params).map_err(|error| {
                SidecarError::kind(SidecarErrorKind::InvalidRequest).with_detail(error.to_string())
            })?;
            if abort.scope == AbortScope::Sdk
                && let Some(service_seq) =
                    shared.service_call_ids.lock().await.remove(&abort.call_id)
                && let Some(call) = shared.service_pending.lock().await.remove(&service_seq)
            {
                send_service_result(
                    shared,
                    ServiceResult {
                        service_seq: call.service_seq,
                        ok: false,
                        value: None,
                        error: Some(ServiceErrorBody {
                            code: "frame.stale".to_owned(),
                            message: "SDK call aborted".to_owned(),
                            detail: None,
                        }),
                    },
                )
                .await;
            }
            Ok(())
        }
        _ if frame.id.is_none() => Ok(()),
        _ => {
            let id = frame.id;
            let response = JsonRpcFrame {
                jsonrpc: "2.0".to_owned(),
                id,
                method: String::new(),
                params: None,
                result: None,
                error: Some(JsonRpcError {
                    code: -32601,
                    message: "method_not_found".to_owned(),
                    data: None,
                }),
            };
            let line = serde_json::to_string(&response).map_err(|error| {
                SidecarError::kind(SidecarErrorKind::Internal).with_detail(error.to_string())
            })?;
            shared.transport.send(&line).await?;
            Ok(())
        }
    }
}

async fn handle_service_call(shared: Arc<RuntimeShared>, call: ServiceCall) {
    let mut service_pending = shared.service_pending.lock().await;
    if service_pending.len() >= MAX_SERVICE_INFLIGHT {
        let result = service_error(&call, "budget.inflight", "too many SDK calls are inflight");
        send_service_result(&shared, result).await;
        return;
    }
    if service_pending.contains_key(&call.service_seq) {
        return;
    }
    service_pending.insert(call.service_seq.clone(), call.clone());
    shared
        .service_call_ids
        .lock()
        .await
        .insert(call.call_id.clone(), call.service_seq.clone());
    drop(service_pending);
    let grants = shared
        .registry
        .lock()
        .await
        .get(&call.plugin_id)
        .map(|plugin| plugin.grants.clone());
    let Some(grants) = grants else {
        shared
            .service_pending
            .lock()
            .await
            .remove(&call.service_seq);
        shared.service_call_ids.lock().await.remove(&call.call_id);
        send_service_result(
            &shared,
            service_error(&call, "extension.not_loaded", "plugin is not loaded"),
        )
        .await;
        return;
    };
    let granted = validate_grant(&call, &grants).and_then(|()| {
        let target = call
            .args
            .get("sessionID")
            .or_else(|| call.args.get("sessionId"))
            .and_then(Value::as_str)
            .unwrap_or(&call.ctx.session_id);
        if shared.allows(&call.plugin_id, &call.ctx.session_id)
            && (shared.sessions.is_none() || target == call.ctx.session_id)
        {
            Ok(())
        } else {
            Err(ServiceErrorBody {
                code: "session.out_of_scope".into(),
                message: "extension outside session scope".into(),
                detail: None,
            })
        }
    });
    if let Err(error) = granted {
        shared
            .service_pending
            .lock()
            .await
            .remove(&call.service_seq);
        shared.service_call_ids.lock().await.remove(&call.call_id);
        send_service_result(
            &shared,
            ServiceResult {
                service_seq: call.service_seq,
                ok: false,
                value: None,
                error: Some(error),
            },
        )
        .await;
        return;
    }
    let router = shared.service_router.read().await.clone();
    let Some(router) = router else {
        shared
            .service_pending
            .lock()
            .await
            .remove(&call.service_seq);
        shared.service_call_ids.lock().await.remove(&call.call_id);
        send_service_result(
            &shared,
            service_error(&call, "service.not_offered", "no SDK router is mounted"),
        )
        .await;
        return;
    };
    let call_result = timeout(shared.policy.request_timeout, router.call(call.clone())).await;
    if shared
        .service_pending
        .lock()
        .await
        .remove(&call.service_seq)
        .is_none()
    {
        shared.service_call_ids.lock().await.remove(&call.call_id);
        return;
    }
    shared.service_call_ids.lock().await.remove(&call.call_id);
    let result = match call_result {
        Ok(result) => result,
        Err(_) => Err(ServiceErrorBody {
            code: "frame.stale".to_owned(),
            message: "SDK service call timed out".to_owned(),
            detail: None,
        }),
    };
    let result = ServiceResult {
        service_seq: call.service_seq,
        ok: result.is_ok(),
        value: result.as_ref().ok().cloned(),
        error: result.err(),
    };
    send_service_result(&shared, result).await;
}

async fn send_service_result(shared: &RuntimeShared, result: ServiceResult) {
    let _ = shared
        .send_notification(METHOD_SERVICE_RESULT, &result)
        .await;
}

fn service_error(call: &ServiceCall, code: &str, message: &str) -> ServiceResult {
    ServiceResult {
        service_seq: call.service_seq.clone(),
        ok: false,
        value: None,
        error: Some(ServiceErrorBody {
            code: code.to_owned(),
            message: message.to_owned(),
            detail: None,
        }),
    }
}

fn replay_after_cursor(event_id: &str, cursor: &Option<String>) -> bool {
    let Some(cursor) = cursor else {
        return true;
    };
    event_order(cursor).is_none_or(|cursor_order| event_order(event_id) > Some(cursor_order))
}

fn event_order(event_id: &str) -> Option<(u128, u64)> {
    event_id
        .strip_prefix('e')
        .and_then(|rest| rest.split_once('.'))
        .and_then(|(epoch, sequence)| Some((epoch.parse().ok()?, sequence.parse().ok()?)))
}

fn truncate_oversized_fields(payload: &mut Option<Value>) -> bool {
    let Some(payload) = payload else {
        return false;
    };
    truncate_oversized_value(payload)
}

fn truncate_oversized_value(value: &mut Value) -> bool {
    let children: Vec<&mut Value> = match value {
        Value::Object(fields) => fields.values_mut().collect(),
        Value::Array(items) => items.iter_mut().collect(),
        _ => Vec::new(),
    };
    let mut truncated = false;
    for child in children {
        truncated |= truncate_oversized_value(child);
    }
    if matches!(value, Value::Object(_) | Value::Array(_)) {
        return truncated;
    }
    let size = serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .unwrap_or(0);
    if size > 64 * 1024 {
        *value = serde_json::json!({"truncated": true});
        truncated = true;
    }
    truncated
}
