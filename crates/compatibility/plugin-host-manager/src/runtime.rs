//! 单元的生命周期（按需拉起、空闲退出、重启）与通道上的 JSON-RPC 分发。

use crate::protocol::*;
use crate::registry::PluginRegistry;
use crate::service::{SidecarServiceRouter, validate_grant};
use crate::transport::SidecarTransport;
use external_wire::boundary::{
    Direction, Frame, FrameError, FrameViolation, decode_frame, encode_frame,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::{Mutex, Notify, RwLock, oneshot};
use tokio::time::{Instant, timeout, timeout_at};

const MAX_EVENT_BUFFER: usize = 4096;
/// 补投时未回执的事件上限，与单元的事件队列容量一致（TS 运行时的 `MAX_QUEUED_EVENTS`）。
const REPLAY_WINDOW: usize = 256;
const MAX_SERVICE_INFLIGHT: usize = 64;
const MAX_RESTART_BACKOFF: Duration = Duration::from_secs(8);

type PendingMap = HashMap<u64, oneshot::Sender<JsonRpcFrame>>;
/// SDK 反向调用按（单元代次, `serviceSeq`）登记：新单元从头编号，与旧单元在途的调用互不相认。
type ServiceKey = (u64, u64);
type ServicePendingMap = HashMap<ServiceKey, ServiceCall>;
/// SDK 调用的 `callId` 也按单元代次登记：旧单元的调用结束时只删自己那一代的索引。
type ServiceCallIdMap = HashMap<(u64, String), ServiceKey>;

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
    /// 单元无调用且没有打开的会话时，过了这段时间退出；`None` 表示不退出。
    pub idle_exit: Option<Duration>,
}

/// 空闲退出时长的缺省值与允许范围（秒），对应 `CODEAGENT_EXTENSION_UNIT_IDLE_EXIT_S`。
pub const DEFAULT_IDLE_EXIT_SECS: u64 = 60;
pub const IDLE_EXIT_RANGE_SECS: std::ops::RangeInclusive<u64> = 10..=600;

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
            idle_exit: Some(Duration::from_secs(DEFAULT_IDLE_EXIT_SECS)),
        }
    }
}

/// 宿主在每次跨会话边界时核验插件与会话的当前授权。
pub type SessionFilter = dyn Fn(&str, &str) -> bool + Send + Sync;

struct RuntimeShared {
    sessions: Option<Arc<SessionFilter>>,
    policy: SidecarPolicy,
    transport: Arc<dyn SidecarTransport>,
    state: RwLock<SidecarState>,
    registry: Mutex<PluginRegistry>,
    /// 各插件清单里声明的 hook（事件、阶段），跨单元代次保留，卸载插件时删除。同步可读：
    /// 工具权限的路由选择是同步的，据此决定交给扩展还是交给下一个处理者。
    declared_hooks: std::sync::RwLock<HashMap<String, Vec<(String, HookPhase)>>>,
    pending: Mutex<PendingMap>,
    call_pending: Mutex<HashMap<String, u64>>,
    service_pending: Mutex<ServicePendingMap>,
    service_call_ids: Mutex<ServiceCallIdMap>,
    service_router: RwLock<Option<Arc<dyn SidecarServiceRouter>>>,
    load_requests: Mutex<Vec<PluginLoadRequest>>,
    /// 登记清单后唤醒等待授权的加载。单元在回复 `plugin/load` 之前发出清单，同一通道上清单先到；
    /// 加载仍按「清单已登记再写授权」处理，不依赖到达顺序。
    manifest_registered: Notify,
    /// 拉起、空闲退出、关停、重启与旧读循环的收尾互斥。
    start_lock: Mutex<()>,
    /// 已进入 [`SidecarBridge::request`]、还没结束的调用数；空闲退出前确认为零。
    active_requests: AtomicUsize,
    /// 每次拉起加一；旧进程的读循环结束时据此判断是否还代表当前单元。
    generation: AtomicU64,
    /// 按代次写出的帧（SDK 结果）持读锁核对代次并写出；换代持写锁。换代总在替换传输之前，
    /// 核对通过的写出因此只会落在发起调用的那个单元上。
    generation_gate: RwLock<()>,
    /// 连续拉起失败的次数，达到 `restart_attempts` 后进入 Degraded。
    start_failures: Mutex<usize>,
    last_activity: Mutex<Instant>,
    open_sessions: Mutex<HashSet<String>>,
    /// 事件标识 `e<纪元>.<序号>`：纪元取桥建立时刻，序号单调递增；回执游标与补投都按它比较先后。
    event_epoch: u128,
    event_sequence: AtomicU64,
    event_buffer: Mutex<VecDeque<EventNotify>>,
    /// 各插件确认处理到的事件，跨单元代次保留；只在卸载插件时删除。
    event_cursors: Mutex<HashMap<String, Option<String>>>,
    /// 收到 `event/ack` 时唤醒补投窗口。
    event_acked: Notify,
    last_event_id: Mutex<Option<String>>,
    next_id: Mutex<u64>,
}

impl RuntimeShared {
    fn allows(&self, plugin: &str, session: &str) -> bool {
        self.sessions
            .as_ref()
            .is_none_or(|check| !session.is_empty() && session != "*" && check(plugin, session))
    }

    fn allows_event(&self, plugin: &str, event: &EventNotify) -> bool {
        self.sessions.is_none()
            || event
                .payload
                .as_ref()
                .and_then(|payload| payload.get("sessionID")?.as_str())
                .is_some_and(|session| self.allows(plugin, session))
    }

    fn allows_call(&self, call: &ServiceCall) -> bool {
        let session = &call.ctx.session_id;
        self.sessions.is_none()
            || (self.allows(&call.plugin_id, session)
                && ["sessionID", "sessionId"].iter().all(|field| {
                    call.args
                        .get(*field)
                        .is_none_or(|value| value.as_str() == Some(session.as_str()))
                }))
    }

    fn allows_registered(&self, requests: &[PluginLoadRequest], session: &str) -> bool {
        self.sessions.is_none()
            || requests.iter().any(|request| {
                self.allows(&request.plugin_id, session)
                    && request
                        .grants
                        .iter()
                        .any(|grant| grant.session_ids.iter().any(|id| id == session))
            })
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
                        id: Some(Some(id)),
                        method: None,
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
            id: id.map(Some),
            method: Some(method.to_owned()),
            params,
            result: None,
            error: None,
        };
        let line = encode(&frame, self.policy.max_frame_bytes)?;
        self.transport.send(&line).await
    }

    async fn touch(&self) {
        *self.last_activity.lock().await = Instant::now();
    }

    async fn is_ready(&self) -> bool {
        *self.state.read().await == SidecarState::Ready
    }
}

fn encode(frame: &JsonRpcFrame, limit: usize) -> Result<String, SidecarError> {
    encode_frame(frame, limit).map_err(|error| match error {
        FrameError::TooLarge(_) => SidecarError::kind(SidecarErrorKind::InvalidRequest)
            .with_detail("frame exceeds maximum size"),
        other => SidecarError::kind(SidecarErrorKind::Internal).with_detail(other.to_string()),
    })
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
    /// 建好桥但不拉起单元；第一次需要单元的调用（或 [`Self::ensure_ready`]）时拉起。
    pub fn new(policy: SidecarPolicy, transport: Arc<dyn SidecarTransport>) -> Self {
        Self::new_scoped(policy, transport, None)
    }

    /// 登记宿主的会话过滤器，按需拉起与重启都沿用它。
    pub fn new_scoped(
        policy: SidecarPolicy,
        transport: Arc<dyn SidecarTransport>,
        sessions: Option<Arc<SessionFilter>>,
    ) -> Self {
        let shared = Arc::new(RuntimeShared {
            sessions,
            state: RwLock::new(SidecarState::Stopped),
            registry: Mutex::new(PluginRegistry::default()),
            declared_hooks: std::sync::RwLock::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
            call_pending: Mutex::new(HashMap::new()),
            service_pending: Mutex::new(HashMap::new()),
            service_call_ids: Mutex::new(HashMap::new()),
            service_router: RwLock::new(None),
            load_requests: Mutex::new(Vec::new()),
            manifest_registered: Notify::new(),
            start_lock: Mutex::new(()),
            active_requests: AtomicUsize::new(0),
            generation: AtomicU64::new(0),
            generation_gate: RwLock::new(()),
            start_failures: Mutex::new(0),
            last_activity: Mutex::new(Instant::now()),
            open_sessions: Mutex::new(HashSet::new()),
            event_epoch: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_millis())
                .unwrap_or_default(),
            event_sequence: AtomicU64::new(0),
            event_buffer: Mutex::new(VecDeque::new()),
            event_cursors: Mutex::new(HashMap::new()),
            event_acked: Notify::new(),
            last_event_id: Mutex::new(None),
            next_id: Mutex::new(1),
            policy,
            transport,
        });
        spawn_idle_watcher(&shared);
        SidecarBridge { shared }
    }

    pub fn is_session_scoped(&self) -> bool {
        self.shared.sessions.is_some()
    }

    /// 建好桥并立即拉起单元、完成握手。
    pub async fn start(
        policy: SidecarPolicy,
        transport: Arc<dyn SidecarTransport>,
    ) -> Result<Self, SidecarError> {
        let bridge = Self::new(policy, transport);
        bridge.ensure_ready().await?;
        Ok(bridge)
    }

    /// 登记一个要装载的插件，不拉起单元；单元每次拉起后都按登记顺序装载。
    pub async fn register_plugin(&self, request: PluginLoadRequest) -> Result<(), SidecarError> {
        self.check_entry(&request)?;
        let mut requests = self.shared.load_requests.lock().await;
        requests.retain(|existing| existing.plugin_id != request.plugin_id);
        requests.push(request);
        Ok(())
    }

    /// 单元未就绪时拉起它、握手并装载登记的插件。返回装载失败的插件；拉起或握手失败时返回错误。
    pub async fn ensure_ready(&self) -> Result<Vec<(String, SidecarError)>, SidecarError> {
        if self.shared.is_ready().await {
            return Ok(Vec::new());
        }
        let _guard = self.shared.start_lock.lock().await;
        match *self.shared.state.read().await {
            SidecarState::Ready => return Ok(Vec::new()),
            SidecarState::Degraded => {
                return Err(SidecarError::kind(SidecarErrorKind::WorkerGone)
                    .with_detail("sidecar is degraded"));
            }
            _ => {}
        }
        *self.shared.state.write().await = SidecarState::Starting;
        match self.cold_start().await {
            Ok(failures) => {
                *self.shared.start_failures.lock().await = 0;
                *self.shared.state.write().await = SidecarState::Ready;
                self.shared.touch().await;
                Ok(failures)
            }
            Err(error) => {
                let _ = self.shared.transport.shutdown().await;
                // 握手不成（版本或必需方法不符）：单元退出、不再拉起，也不计入重启次数。
                if handshake_rejected(&error) {
                    *self.shared.state.write().await = SidecarState::Degraded;
                    return Err(error);
                }
                let mut failures = self.shared.start_failures.lock().await;
                *failures += 1;
                *self.shared.state.write().await =
                    if *failures >= self.shared.policy.restart_attempts.max(1) {
                        SidecarState::Degraded
                    } else {
                        SidecarState::Stopped
                    };
                Err(error)
            }
        }
    }

    /// 只为有权使用插件的会话拉起和保留单元。
    pub async fn session_opened(&self, session_id: &str) -> bool {
        if self.is_session_scoped()
            && !self
                .shared
                .allows_registered(&self.shared.load_requests.lock().await, session_id)
        {
            return false;
        }
        self.shared
            .open_sessions
            .lock()
            .await
            .insert(session_id.to_owned());
        true
    }

    /// 标记一个会话已关闭，空闲计时从此刻起算。
    pub async fn session_closed(&self, session_id: &str) {
        if self.shared.open_sessions.lock().await.remove(session_id) {
            self.shared.touch().await;
        }
    }

    /// 登记的授权是上限。每次拉起时取交集，已撤销全部授权的插件跳过装载。
    fn filter_load_request(&self, request: &mut PluginLoadRequest) -> bool {
        if !self.is_session_scoped() {
            return true;
        }
        for grant in &mut request.grants {
            grant
                .session_ids
                .retain(|id| self.shared.allows(&request.plugin_id, id));
        }
        request
            .grants
            .iter()
            .any(|grant| !grant.session_ids.is_empty())
    }

    async fn cold_start(&self) -> Result<Vec<(String, SidecarError)>, SidecarError> {
        *self.shared.registry.lock().await = PluginRegistry::default();
        self.retire_reader().await;
        self.shared.service_pending.lock().await.clear();
        self.shared.service_call_ids.lock().await.clear();
        self.shared.transport.connect().await?;
        self.spawn_reader().await;
        self.initialize().await?;
        let requests = self.shared.load_requests.lock().await.clone();
        let mut failures = Vec::new();
        for mut request in requests {
            if !self.filter_load_request(&mut request) {
                continue;
            }
            match self.load_now(&request).await {
                Ok(_) => self.restore_event_cursor(&request.plugin_id).await,
                Err(error) => failures.push((request.plugin_id.clone(), error)),
            }
        }
        self.replay_events().await;
        Ok(failures)
    }

    /// 没有调用、没有打开的会话、空闲已满时让单元退出；登记的插件与清单保留，下次调用重新拉起。
    async fn stop_if_idle(&self) -> bool {
        let Some(idle) = self.shared.policy.idle_exit else {
            return false;
        };
        if !self.idle_for(idle).await {
            return false;
        }
        let _guard = self.shared.start_lock.lock().await;
        if !self.shared.is_ready().await || !self.idle_for(idle).await {
            return false;
        }
        // 先离开 Ready：之后进来的调用不走就绪快路径，等拉起锁，退出完成后重新拉起。已进入的调用
        // 在离开 Ready 之前计过数（`active_requests`），这里再确认一次，有就放弃退出。
        *self.shared.state.write().await = SidecarState::Stopping;
        if !self.idle_now().await {
            *self.shared.state.write().await = SidecarState::Ready;
            return false;
        }
        let params = serde_json::json!({});
        let _: Result<Value, _> = self
            .request_now(
                METHOD_SHUTDOWN,
                &params,
                self.shared.policy.shutdown_timeout,
                None,
            )
            .await;
        self.retire_reader().await;
        let _ = self.shared.transport.shutdown().await;
        *self.shared.state.write().await = SidecarState::Stopped;
        true
    }

    async fn idle_for(&self, idle: Duration) -> bool {
        self.shared.is_ready().await
            && self.idle_now().await
            && self.shared.last_activity.lock().await.elapsed() >= idle
    }

    async fn idle_now(&self) -> bool {
        if self.is_session_scoped() {
            let requests = self.shared.load_requests.lock().await;
            self.shared
                .open_sessions
                .lock()
                .await
                .retain(|session| self.shared.allows_registered(&requests, session));
        }
        self.shared.active_requests.load(Ordering::SeqCst) == 0
            && self.shared.pending.lock().await.is_empty()
            && self.shared.service_pending.lock().await.is_empty()
            && self.shared.open_sessions.lock().await.is_empty()
    }

    /// 让当前读循环失效：内核主动结束单元之前调用，旧读循环结束时不再改动状态或关停传输。
    async fn retire_reader(&self) {
        let _gate = self.shared.generation_gate.write().await;
        self.shared.generation.fetch_add(1, Ordering::AcqRel);
    }

    async fn spawn_reader(&self) {
        let generation = {
            let _gate = self.shared.generation_gate.write().await;
            self.shared.generation.fetch_add(1, Ordering::AcqRel) + 1
        };
        tokio::spawn(reader_loop(Arc::clone(&self.shared), generation));
    }

    /// 插件在新单元里装载后，接上它跨代保留的事件游标。
    async fn restore_event_cursor(&self, plugin_id: &str) {
        let cursor = self
            .shared
            .event_cursors
            .lock()
            .await
            .get(plugin_id)
            .cloned();
        if let Some(cursor) = cursor {
            self.shared
                .registry
                .lock()
                .await
                .restore_event_cursor(plugin_id, cursor);
        }
    }

    fn check_entry(&self, request: &PluginLoadRequest) -> Result<(), SidecarError> {
        if self.is_session_scoped() {
            let mut sessions = request
                .grants
                .iter()
                .flat_map(|grant| &grant.session_ids)
                .peekable();
            if sessions.peek().is_none()
                || sessions.any(|id| !self.shared.allows(&request.plugin_id, id))
            {
                return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                    .with_detail("unscoped extension grant"));
            }
        }
        if !self.shared.policy.allowed_entries.is_empty()
            && !self
                .shared
                .policy
                .allowed_entries
                .iter()
                .any(|entry| entry.as_ref() == request.entry.as_str())
        {
            return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                .with_detail("plugin entry is not allowed"));
        }
        Ok(())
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

    /// 插件确认处理到的最后一个事件。
    pub async fn event_cursor(&self, plugin_id: &str) -> Option<String> {
        self.shared
            .registry
            .lock()
            .await
            .get(plugin_id)
            .and_then(|plugin| plugin.event_cursor.clone())
    }

    pub async fn tools(&self) -> Vec<crate::protocol::PluginTool> {
        // 工具目录在进程内共享，不发布会话私有工具。
        if self.is_session_scoped() {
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

    /// 在运行中的单元里装载一个插件，并登记它，单元重新拉起后照样装载。
    pub async fn load_plugin(
        &self,
        request: PluginLoadRequest,
    ) -> Result<PluginLoadResponse, SidecarError> {
        self.check_entry(&request)?;
        self.ensure_ready().await?;
        let response = self.load_now(&request).await?;
        let mut requests = self.shared.load_requests.lock().await;
        requests.retain(|existing| existing.plugin_id != request.plugin_id);
        requests.push(request);
        Ok(response)
    }

    async fn load_now(
        &self,
        request: &PluginLoadRequest,
    ) -> Result<PluginLoadResponse, SidecarError> {
        self.check_entry(request)?;
        let response: PluginLoadResponse = self
            .request_now(
                METHOD_PLUGIN_LOAD,
                request,
                self.shared.policy.request_timeout,
                None,
            )
            .await?;
        if response.plugin_id != request.plugin_id {
            return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                .with_detail("plugin id mismatch"));
        }
        self.grant_after_manifest(&request.plugin_id, &request.grants)
            .await?;
        Ok(response)
    }

    pub async fn unload_plugin(&self, plugin_id: &str) -> Result<(), SidecarError> {
        let params = PluginUnloadRequest {
            plugin_id: plugin_id.to_owned(),
        };
        let _active = self.begin_request().await?;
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
        self.shared.event_cursors.lock().await.remove(plugin_id);
        if let Ok(mut declared) = self.shared.declared_hooks.write() {
            declared.remove(plugin_id);
        }
        let mut registry = self.shared.registry.lock().await;
        if registry.unload(plugin_id).is_err() {
            return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                .with_detail("plugin is not loaded"));
        }
        Ok(())
    }

    /// 有没有已登记的插件声明了这个事件与阶段的 hook。只读内存里的清单，不拉起单元。
    pub fn listens(&self, event: &str, phase: HookPhase) -> bool {
        self.listens_for_session(event, phase, "")
    }

    pub fn listens_for_session(&self, event: &str, phase: HookPhase, session_id: &str) -> bool {
        self.shared.declared_hooks.read().is_ok_and(|declared| {
            declared.iter().any(|(plugin, hooks)| {
                self.shared.allows(plugin, session_id)
                    && hooks.iter().any(|(declared_event, declared_phase)| {
                        declared_event == event && *declared_phase == phase
                    })
            })
        })
    }

    pub async fn invoke(
        &self,
        mut request: HookInvokeRequest,
    ) -> Result<HookInvokeResponse, SidecarError> {
        if self.is_session_scoped()
            && !request
                .batch
                .iter()
                .any(|id| self.shared.allows(id, &request.ctx.session_id))
        {
            return Ok(HookInvokeResponse {
                plugins: Vec::new(),
            });
        }
        let _active = self.begin_request().await?;
        if self.is_session_scoped() {
            // 拉起期间插件可能加载失败或被撤权，不能把空批次交给单元广播。
            let registry = self.shared.registry.lock().await;
            request.batch.retain(|id| {
                registry.contains(id) && self.shared.allows(id, &request.ctx.session_id)
            });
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
        if self.is_session_scoped() {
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
        let check_session = || {
            if self
                .shared
                .allows(&request.plugin_id, &request.context.session_id)
            {
                Ok(())
            } else {
                Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                    .with_detail("extension outside session scope"))
            }
        };
        check_session()?;
        let _active = self.begin_request().await?;
        check_session()?;
        let timeout = Duration::from_millis(request.budget_ms.max(1));
        let response = self
            .request(
                METHOD_TOOL_EXECUTE,
                &request,
                timeout,
                Some((request.context.call_id.clone(), AbortScope::Tool)),
            )
            .await?;
        check_session()?;
        Ok(response)
    }

    /// 投递旁听事件，事件标识由桥统一分配。单元不在线时只进缓冲，不为事件拉起单元；单元下次拉起后补投。
    pub async fn notify_event(&self, mut event: EventNotify) -> Result<(), SidecarError> {
        if external_wire::boundary::event(METHOD_EVENT_NOTIFY, &event.r#type).is_none() {
            tracing::warn!(event = %event.r#type, "event.unknown: not registered in x-cordis-events");
            return Ok(());
        }
        // 与补投共用缓冲锁：判在线、写出与入缓冲之间，单元不会从补投切到在线。
        let mut buffer = self.shared.event_buffer.lock().await;
        let online = self.shared.is_ready().await;
        if self.is_session_scoped() {
            // 离线时尚无清单，只缓冲此刻已登记且获授权的目标。补投时再次核验。
            let mut targets = if online {
                self.shared.registry.lock().await.plugin_ids()
            } else {
                self.shared
                    .load_requests
                    .lock()
                    .await
                    .iter()
                    .map(|r| r.plugin_id.clone())
                    .collect()
            };
            targets.retain(|id| {
                event.plugin_ids.as_ref().is_none_or(|ids| ids.contains(id))
                    && self.shared.allows_event(id, &event)
            });
            if targets.is_empty() {
                return Ok(());
            }
            event.plugin_ids = Some(targets);
        }
        let sequence = self.shared.event_sequence.fetch_add(1, Ordering::AcqRel) + 1;
        event.id = format!("e{}.{sequence}", self.shared.event_epoch);
        event.replayed = false;
        event.truncated = truncate_oversized_fields(&mut event.payload);
        if event.truncated && online {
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
                            through: event.id.clone(),
                            dropped_count: 0,
                            reason: "field.too.large".to_owned(),
                        },
                    )
                    .await;
            }
        }
        if online {
            self.shared
                .send_notification(METHOD_EVENT_NOTIFY, &event)
                .await?;
        }
        if buffer.len() == MAX_EVENT_BUFFER {
            let dropped = buffer.pop_front();
            *self.shared.last_event_id.lock().await = Some(event.id.clone());
            if let Some(dropped) = dropped
                && online
            {
                let all_plugins = self.shared.registry.lock().await.plugin_ids();
                let targets = dropped.plugin_ids.clone().unwrap_or(all_plugins);
                for plugin_id in targets {
                    if !self.shared.allows_event(&plugin_id, &dropped) {
                        continue;
                    }
                    let _ = self
                        .shared
                        .send_notification(
                            METHOD_EVENT_TRUNCATED,
                            &EventTruncated {
                                plugin_id,
                                cursor: dropped.id.clone(),
                                through: dropped.id.clone(),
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
        // 单独的游标不携带可信的会话标识。
        if self.is_session_scoped() || !self.shared.is_ready().await {
            return Ok(());
        }
        self.shared
            .send_notification(METHOD_EVENT_TRUNCATED, &notification)
            .await
    }

    pub async fn abort(&self, scope: AbortScope, call_id: &str) -> Result<(), SidecarError> {
        let _gate = self.shared.generation_gate.read().await;
        if !self.shared.is_ready().await {
            return Ok(());
        }
        let generation = self.shared.generation.load(Ordering::Acquire);
        let request_id = match scope {
            AbortScope::Hook | AbortScope::Tool => {
                let Some(id) = self.shared.call_pending.lock().await.remove(call_id) else {
                    return Ok(());
                };
                let Some(sender) = self.shared.take_pending(id).await else {
                    return Ok(());
                };
                let _ = sender.send(JsonRpcFrame::error_reply(
                    Some(id),
                    external_wire::boundary::STALE,
                    "stale",
                    "frame.stale",
                ));
                id
            }
            AbortScope::Sdk => {
                let index = (generation, call_id.to_owned());
                let Some(key) = self.shared.service_call_ids.lock().await.remove(&index) else {
                    return Ok(());
                };
                let Some(call) = self.shared.service_pending.lock().await.remove(&key) else {
                    return Ok(());
                };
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
                call.service_seq
            }
        };
        let params = AbortRequest {
            call_id: call_id.to_owned(),
            request_id,
            scope,
        };
        self.shared
            .send_notification(
                METHOD_SIGNAL_ABORT,
                &AbortRequest {
                    call_id: call_id.to_owned(),
                    request_id,
                    scope,
                },
            )
            .await
    }

    pub async fn shutdown(self) -> Result<(), SidecarError> {
        let _guard = self.shared.start_lock.lock().await;
        if !self.shared.is_ready().await {
            self.shared.transport.shutdown().await?;
            *self.shared.state.write().await = SidecarState::Stopped;
            return Ok(());
        }
        let params = serde_json::json!({});
        let _: Value = self
            .request_now(
                METHOD_SHUTDOWN,
                &params,
                self.shared.policy.shutdown_timeout,
                None,
            )
            .await?;
        self.retire_reader().await;
        self.shared.transport.shutdown().await?;
        *self.shared.state.write().await = SidecarState::Stopped;
        Ok(())
    }

    pub async fn restart(&self, _reason: RestartReason) -> Result<(), SidecarError> {
        let _guard = self.shared.start_lock.lock().await;
        *self.shared.state.write().await = SidecarState::Restarting;
        self.retire_reader().await;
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
                Err(error)
                    if handshake_rejected(&error)
                        || attempt == self.shared.policy.restart_attempts - 1 =>
                {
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

    /// 等到该插件的清单已登记再写入授权；在请求超时内清单仍未到达时按加载失败处理。
    async fn grant_after_manifest(
        &self,
        plugin_id: &str,
        grants: &[HookGrant],
    ) -> Result<(), SidecarError> {
        let deadline = Instant::now() + self.shared.policy.request_timeout;
        loop {
            let registered = self.shared.manifest_registered.notified();
            tokio::pin!(registered);
            registered.as_mut().enable();
            if self
                .shared
                .registry
                .lock()
                .await
                .set_grants(plugin_id, grants.to_vec())
                .is_ok()
            {
                return Ok(());
            }
            if timeout_at(deadline, registered).await.is_err() {
                return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                    .with_detail("plugin manifest was not reported"));
            }
        }
    }

    async fn reconnect_and_reload(&self) -> Result<(), SidecarError> {
        self.shared.transport.connect().await?;
        let result = self.reconnect_inner().await;
        if result.is_err() {
            let _ = self.shared.transport.shutdown().await;
        }
        result
    }

    async fn reconnect_inner(&self) -> Result<(), SidecarError> {
        self.spawn_reader().await;
        self.initialize().await?;
        let requests = self.shared.load_requests.lock().await.clone();
        for mut request in requests {
            if !self.filter_load_request(&mut request) {
                continue;
            }
            self.load_now(&request).await?;
            self.restore_event_cursor(&request.plugin_id).await;
        }
        self.replay_events().await;
        Ok(())
    }

    /// 补投缓冲里游标之后的事件，并在同一把缓冲锁里切到 Ready：补投期间新到的事件只进缓冲，
    /// 切换之后的事件在线投递，不会落在两者之间。未回执的补投事件到 [`REPLAY_WINDOW`] 条时等回执再发；
    /// 一个请求超时内等不到回执，剩下的事件不再补投，按插件发 `event/truncated`。
    async fn replay_events(&self) {
        let buffer = self.shared.event_buffer.lock().await;
        let events: Vec<EventNotify> = buffer.iter().cloned().collect();
        let mut outstanding = VecDeque::new();
        for (index, event) in events.iter().enumerate() {
            let mut targets = self.replay_targets(event).await;
            if targets.is_empty() {
                continue;
            }
            if !self.wait_replay_window(&mut outstanding).await {
                self.truncate_replay(&events[index..]).await;
                break;
            }
            targets.retain(|id| self.shared.allows_event(id, event));
            if targets.is_empty() {
                continue;
            }
            outstanding.push_back((event.id.clone(), targets.clone()));
            let mut replayed = event.clone();
            replayed.plugin_ids = Some(targets);
            replayed.replayed = true;
            let _ = self
                .shared
                .send_notification(METHOD_EVENT_NOTIFY, &replayed)
                .await;
        }
        *self.shared.state.write().await = SidecarState::Ready;
        drop(buffer);
    }

    /// 一条缓冲事件要补投给哪些插件：已装载、且游标在它之前。
    async fn replay_targets(&self, event: &EventNotify) -> Vec<String> {
        let registry = self.shared.registry.lock().await;
        let candidates = event
            .plugin_ids
            .clone()
            .unwrap_or_else(|| registry.plugin_ids());
        candidates
            .into_iter()
            .filter(|plugin_id| {
                self.shared.allows_event(plugin_id, event)
                    && registry
                        .get(plugin_id)
                        .is_some_and(|plugin| replay_after_cursor(&event.id, &plugin.event_cursor))
            })
            .collect()
    }

    /// 补投窗口有空位时返回真；一个请求超时内没有回执腾出空位时返回假。
    async fn wait_replay_window(&self, outstanding: &mut VecDeque<(String, Vec<String>)>) -> bool {
        let deadline = Instant::now() + self.shared.policy.request_timeout;
        loop {
            let acked = self.shared.event_acked.notified();
            tokio::pin!(acked);
            acked.as_mut().enable();
            {
                let registry = self.shared.registry.lock().await;
                outstanding.retain(|(event_id, targets)| {
                    targets.iter().any(|plugin_id| {
                        registry.get(plugin_id).is_some_and(|plugin| {
                            replay_after_cursor(event_id, &plugin.event_cursor)
                        })
                    })
                });
            }
            if outstanding.len() < REPLAY_WINDOW {
                return true;
            }
            if timeout_at(deadline, acked).await.is_err() {
                return false;
            }
        }
    }

    /// 补投停在 `remaining` 开头：每个插件收到一条 `event/truncated`，起点是它第一条没补投的事件。
    async fn truncate_replay(&self, remaining: &[EventNotify]) {
        let mut dropped: Vec<(String, String, String, u64)> = Vec::new();
        for event in remaining {
            for plugin_id in self.replay_targets(event).await {
                match dropped.iter_mut().find(|(id, _, _, _)| *id == plugin_id) {
                    Some((_, _, through, count)) => {
                        through.clone_from(&event.id);
                        *count += 1;
                    }
                    None => dropped.push((plugin_id, event.id.clone(), event.id.clone(), 1)),
                }
            }
        }
        tracing::warn!(
            plugins = dropped.len(),
            "event.replay_stalled: unit stopped acknowledging replayed events"
        );
        for (plugin_id, cursor, through, dropped_count) in dropped {
            let _ = self
                .shared
                .send_notification(
                    METHOD_EVENT_TRUNCATED,
                    &EventTruncated {
                        plugin_id,
                        cursor,
                        through,
                        dropped_count,
                        reason: "replay.stalled".to_owned(),
                    },
                )
                .await;
        }
    }

    async fn initialize(&self) -> Result<(), SidecarError> {
        let params = InitializeParams {
            protocol_versions: vec![PROTOCOL_VERSION.to_owned()],
            ecosystem: "codeagent".to_owned(),
            debug: false,
            security_plugin_ids: None,
            workspace: self.shared.policy.workspace.to_string().into(),
            adapters: vec![AdapterDeclaration {
                ecosystem: "codeagent".to_owned(),
                api: "codeagent-extension".to_owned(),
                baseline: "3.x".to_owned(),
                accepts: ">=3.0 <4.0".to_owned(),
            }],
        };
        // 版本协商之前只读 protocolVersion：选了别的版本的单元可能带着本版本不认识的字段，按版本不符
        // 处理；版本一致后再按本版本的契约严格解码。
        let value: Value = self
            .request_now(
                METHOD_INITIALIZE,
                &params,
                self.shared.policy.init_timeout,
                None,
            )
            .await?;
        let version = value
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if version != PROTOCOL_VERSION {
            return Err(
                SidecarError::kind(SidecarErrorKind::ProtocolMismatch).with_detail(format!(
                    "unit.protocol_mismatch: sidecar speaks {version:?}"
                )),
            );
        }
        let result: InitializeResult = serde_json::from_value(value).map_err(|error| {
            SidecarError::kind(SidecarErrorKind::ProtocolMismatch)
                .with_detail(format!("unit.protocol_mismatch: {error}"))
        })?;
        let missing = missing_methods(&result.methods);
        if !missing.is_empty() {
            return Err(SidecarError::kind(SidecarErrorKind::MethodMissing)
                .with_detail(format!("unit.method_missing: {}", missing.join(", "))));
        }
        Ok(())
    }

    async fn next_request_id(&self) -> u64 {
        let mut next = self.shared.next_id.lock().await;
        let id = *next;
        *next = next.checked_add(1).unwrap_or(1);
        id
    }

    /// 占用空闲计数后拉起单元，调用者在握手结束后核验会话权限。
    async fn begin_request(&self) -> Result<ActiveRequest, SidecarError> {
        let active = ActiveRequest::enter(&self.shared);
        self.ensure_ready().await?;
        Ok(active)
    }

    async fn request<TRequest: serde::Serialize, TResult: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        params: &TRequest,
        request_timeout: Duration,
        call_id: Option<(String, AbortScope)>,
    ) -> Result<TResult, SidecarError> {
        let result = self
            .request_now(method, params, request_timeout, call_id)
            .await;
        self.shared.touch().await;
        result
    }

    /// 在当前通道上发请求，不拉起单元；拉起与关停流程内部使用。
    async fn request_now<TRequest: serde::Serialize, TResult: serde::de::DeserializeOwned>(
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
        // 登记随守卫撤销：正常结束时显式撤销，调用方中途丢弃 future 时由守卫撤销。
        let mut registration = PendingRegistration::new(&self.shared, id);
        if let Some((call_id, scope)) = call_id
            && matches!(scope, AbortScope::Hook | AbortScope::Tool)
        {
            self.shared
                .call_pending
                .lock()
                .await
                .insert(call_id.clone(), id);
            registration.call_id = Some(call_id);
        }
        if let Err(error) = self.shared.send_raw(method, Some(id), params).await {
            registration.release().await;
            return Err(error);
        }
        let outcome = timeout(request_timeout, receiver).await;
        registration.release().await;
        let frame = match outcome {
            Ok(Ok(frame)) => frame,
            Ok(Err(_)) => return Err(SidecarError::kind(SidecarErrorKind::WorkerGone)),
            Err(_) => {
                return Err(SidecarError::kind(SidecarErrorKind::RequestTimeout)
                    .with_detail(format!("request {id} timed out")));
            }
        };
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

/// 握手被单元拒绝或单元不合本版本契约：不重启。
fn handshake_rejected(error: &SidecarError) -> bool {
    matches!(
        error.kind,
        SidecarErrorKind::ProtocolMismatch | SidecarErrorKind::MethodMissing
    )
}

/// 单元握手时没有声明的必需方法（内核发往单元的方向）。
fn missing_methods(declared: &[String]) -> Vec<&'static str> {
    external_wire::boundary::METHODS
        .iter()
        .filter(|spec| spec.required && spec.direction != Direction::UnitToKernel)
        .map(|spec| spec.name)
        .filter(|name| !declared.iter().any(|method| method == name))
        .collect()
}

/// [`SidecarBridge::request`] 期间占一个在途计数，守卫释放时归还。
struct ActiveRequest(Arc<RuntimeShared>);

impl ActiveRequest {
    fn enter(shared: &Arc<RuntimeShared>) -> Self {
        shared.active_requests.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(shared))
    }
}

impl Drop for ActiveRequest {
    fn drop(&mut self) {
        self.0.active_requests.fetch_sub(1, Ordering::SeqCst);
    }
}

/// 一个在途请求在 `pending` 与 `call_pending` 里的登记。
struct PendingRegistration {
    shared: Arc<RuntimeShared>,
    id: u64,
    call_id: Option<String>,
    armed: bool,
}

impl PendingRegistration {
    fn new(shared: &Arc<RuntimeShared>, id: u64) -> Self {
        Self {
            shared: Arc::clone(shared),
            id,
            call_id: None,
            armed: true,
        }
    }

    async fn release(mut self) {
        self.armed = false;
        unregister(&self.shared, self.id, self.call_id.take()).await;
    }
}

impl Drop for PendingRegistration {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let shared = Arc::clone(&self.shared);
        let (id, call_id) = (self.id, self.call_id.take());
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move { unregister(&shared, id, call_id).await });
        }
    }
}

/// 撤销一个请求的登记；`callId` 已被同名的新请求占用时不动它。
async fn unregister(shared: &RuntimeShared, id: u64, call_id: Option<String>) {
    shared.pending.lock().await.remove(&id);
    if let Some(call_id) = call_id {
        let mut calls = shared.call_pending.lock().await;
        if calls.get(&call_id) == Some(&id) {
            calls.remove(&call_id);
        }
    }
}

async fn reader_loop(shared: Arc<RuntimeShared>, generation: u64) {
    let error = loop {
        match shared.transport.recv().await {
            Ok(Some(line)) => match decode_frame(&line) {
                Ok(frame) => {
                    if let Err(error) = handle_frame(&shared, frame, generation).await {
                        tracing_sidecar_error(&error);
                    }
                }
                Err(error) => tracing::warn!(%error, "frame.invalid: dropped undecodable frame"),
            },
            Ok(None) => break SidecarError::kind(SidecarErrorKind::WorkerGone),
            Err(error) => {
                tracing_sidecar_error(&error);
                break error;
            }
        }
    };
    // 收尾与拉起互斥：拿到拉起锁后代次仍是自己，才代表当前单元；已经换了新进程时不再改动状态，
    // 也不碰新进程的传输。
    let _guard = shared.start_lock.lock().await;
    if shared.generation.load(Ordering::Acquire) != generation {
        return;
    }
    shared.fail_pending(error).await;
    shared.service_pending.lock().await.clear();
    shared.service_call_ids.lock().await.clear();
    let mut state = shared.state.write().await;
    if matches!(
        *state,
        SidecarState::Ready | SidecarState::Starting | SidecarState::Stopping
    ) {
        *state = SidecarState::Stopped;
    }
    drop(state);
    let _ = shared.transport.shutdown().await;
}

fn spawn_idle_watcher(shared: &Arc<RuntimeShared>) {
    let Some(idle) = shared.policy.idle_exit else {
        return;
    };
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let weak = Arc::downgrade(shared);
    let tick = (idle / 4).clamp(Duration::from_millis(10), Duration::from_secs(5));
    handle.spawn(async move {
        loop {
            tokio::time::sleep(tick).await;
            let Some(shared) = weak.upgrade() else {
                break;
            };
            SidecarBridge { shared }.stop_if_idle().await;
        }
    });
}

fn tracing_sidecar_error(error: &SidecarError) {
    if let Some(detail) = &error.detail {
        eprintln!("plugin-host-manager transport error: {detail}");
    }
}

async fn handle_frame(
    shared: &Arc<RuntimeShared>,
    frame: JsonRpcFrame,
    generation: u64,
) -> Result<(), SidecarError> {
    // 分派或配对之前按字段组合与方法登记检查（boundary-wire 的 JsonRpcFrame::inbound）。
    match frame.inbound(Direction::UnitToKernel) {
        Ok(Frame::Reply { id }) => {
            if let Some(sender) = shared.take_pending(id).await {
                let _ = sender.send(frame);
            }
            return Ok(());
        }
        Ok(Frame::UnpairedError) => {
            tracing::warn!(error = ?frame.error, "unit reported an error it could not pair");
            return Ok(());
        }
        Ok(Frame::Request { id, method }) => {
            // 单元不向内核发请求；登记里方向对的请求也没有内核侧实现。
            return reject_request(
                shared,
                id,
                external_wire::boundary::METHOD_NOT_FOUND,
                &format!("method not found: {method}"),
            )
            .await;
        }
        Ok(Frame::Notification { .. }) => {}
        Err(error) => {
            tracing::warn!(?error, "frame.invalid: dropped frame from unit");
            let (code, message) = match error {
                FrameViolation::UnknownMethod => (
                    external_wire::boundary::METHOD_NOT_FOUND,
                    "method not found".to_owned(),
                ),
                FrameViolation::Misrouted => (
                    external_wire::boundary::INVALID_REQUEST,
                    "misrouted frame".to_owned(),
                ),
                FrameViolation::Invalid(reason) => {
                    (external_wire::boundary::INVALID_REQUEST, reason.to_owned())
                }
            };
            // 带 id、像回复的坏帧：结束对应的在途请求，不让它等到超时。
            if let Some(id) = frame.id.flatten() {
                if frame.method.is_none() {
                    if let Some(sender) = shared.take_pending(id).await {
                        let _ = sender.send(JsonRpcFrame::error_reply(
                            Some(id),
                            code,
                            &message,
                            "protocol.invalid_request",
                        ));
                    }
                } else {
                    return reject_request(shared, id, code, &message).await;
                }
            }
            return Ok(());
        }
    }
    match frame.method.as_deref().unwrap_or_default() {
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
            if let Ok(mut declared) = shared.declared_hooks.write() {
                let hooks = report
                    .hooks
                    .iter()
                    .map(|hook| (hook.event.clone(), hook.phase))
                    .collect();
                declared.insert(report.plugin_id.clone(), hooks);
            }
            shared.manifest_registered.notify_waiters();
            Ok(())
        }
        METHOD_EVENT_ACK => {
            let params = frame
                .params
                .ok_or_else(|| SidecarError::kind(SidecarErrorKind::Internal))?;
            let ack: EventAck = serde_json::from_value(params).map_err(|error| {
                SidecarError::kind(SidecarErrorKind::Internal).with_detail(error.to_string())
            })?;
            let cursor = {
                let mut registry = shared.registry.lock().await;
                registry
                    .acknowledge(&ack.plugin_id, ack.cursor)
                    .map_err(|error| {
                        SidecarError::kind(SidecarErrorKind::InvalidRequest).with_detail(error)
                    })?;
                registry
                    .get(&ack.plugin_id)
                    .and_then(|plugin| plugin.event_cursor.clone())
            };
            shared
                .event_cursors
                .lock()
                .await
                .insert(ack.plugin_id, cursor);
            shared.event_acked.notify_waiters();
            Ok(())
        }
        METHOD_SERVICE_CALL => {
            let params = frame
                .params
                .ok_or_else(|| SidecarError::kind(SidecarErrorKind::Internal))?;
            let call: ServiceCall = serde_json::from_value(params).map_err(|error| {
                SidecarError::kind(SidecarErrorKind::Internal).with_detail(error.to_string())
            })?;
            tokio::spawn(handle_service_call(Arc::clone(shared), call, generation));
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
            if abort.scope == AbortScope::Sdk {
                let key = (generation, abort.request_id);
                let mut pending = shared.service_pending.lock().await;
                if pending
                    .get(&key)
                    .is_some_and(|call| call.call_id == abort.call_id)
                {
                    let call = pending.remove(&key).expect("matched an in-flight call");
                    let mut call_ids = shared.service_call_ids.lock().await;
                    let index = (generation, abort.call_id);
                    if call_ids.get(&index) == Some(&key) {
                        call_ids.remove(&index);
                    }
                    drop(call_ids);
                    drop(pending);
                    send_service_result_for(
                        shared,
                        generation,
                        service_error(&call, "frame.stale", "SDK call aborted"),
                    )
                    .await;
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

async fn reject_request(
    shared: &RuntimeShared,
    id: u64,
    code: i32,
    message: &str,
) -> Result<(), SidecarError> {
    let reason = if code == external_wire::boundary::METHOD_NOT_FOUND {
        "protocol.method_not_found"
    } else {
        "protocol.invalid_request"
    };
    let line = encode(
        &JsonRpcFrame::error_reply(Some(id), code, message, reason),
        shared.policy.max_frame_bytes,
    )?;
    shared.transport.send(&line).await
}

async fn handle_service_call(shared: Arc<RuntimeShared>, call: ServiceCall, generation: u64) {
    let key: ServiceKey = (generation, call.service_seq);
    let mut service_pending = shared.service_pending.lock().await;
    if service_pending.len() >= MAX_SERVICE_INFLIGHT {
        drop(service_pending);
        let result = service_error(&call, "budget.inflight", "too many SDK calls are inflight");
        send_service_result_for(&shared, generation, result).await;
        return;
    }
    if service_pending.contains_key(&key) {
        return;
    }
    service_pending.insert(key, call.clone());
    let index = (generation, call.call_id.clone());
    shared
        .service_call_ids
        .lock()
        .await
        .insert(index.clone(), key);
    drop(service_pending);
    let grants = shared
        .registry
        .lock()
        .await
        .get(&call.plugin_id)
        .map(|plugin| plugin.grants.clone());
    let Some(grants) = grants else {
        shared.service_pending.lock().await.remove(&key);
        shared.service_call_ids.lock().await.remove(&index);
        send_service_result_for(
            &shared,
            generation,
            service_error(&call, "extension.not_loaded", "plugin is not loaded"),
        )
        .await;
        return;
    };
    let verify_scope = || {
        if shared.allows_call(&call) {
            Ok(())
        } else {
            Err(ServiceErrorBody {
                code: "session.out_of_scope".into(),
                message: "extension outside session scope".into(),
                detail: None,
            })
        }
    };
    if let Err(error) = verify_scope().and_then(|()| validate_grant(&call, &grants)) {
        shared.service_pending.lock().await.remove(&key);
        shared.service_call_ids.lock().await.remove(&index);
        send_service_result_for(
            &shared,
            generation,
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
        shared.service_pending.lock().await.remove(&key);
        shared.service_call_ids.lock().await.remove(&index);
        send_service_result_for(
            &shared,
            generation,
            service_error(&call, "service.not_offered", "no SDK router is mounted"),
        )
        .await;
        return;
    };
    if shared.generation.load(Ordering::Acquire) != generation {
        shared.service_pending.lock().await.remove(&key);
        shared.service_call_ids.lock().await.remove(&index);
        return;
    }
    let call_result = timeout(shared.policy.request_timeout, router.call(call.clone())).await;
    if shared.service_pending.lock().await.remove(&key).is_none() {
        shared.service_call_ids.lock().await.remove(&index);
        return;
    }
    shared.service_call_ids.lock().await.remove(&index);
    let result = match call_result {
        Ok(result) => verify_scope().and(result),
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
    send_service_result_for(&shared, generation, result).await;
}

/// 只把结果写给发起调用的那一代单元；单元已换代时丢弃。核对与写出都在代次读锁里，期间不会换代。
async fn send_service_result_for(shared: &RuntimeShared, generation: u64, result: ServiceResult) {
    let _gate = shared.generation_gate.read().await;
    if shared.generation.load(Ordering::Acquire) != generation {
        return;
    }
    send_service_result(shared, result).await;
}

async fn send_service_result(shared: &RuntimeShared, result: ServiceResult) {
    let _ = shared
        .send_notification(METHOD_SERVICE_RESULT, &result)
        .await;
}

fn service_error(call: &ServiceCall, code: &str, message: &str) -> ServiceResult {
    ServiceResult {
        service_seq: call.service_seq,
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

fn truncate_oversized_fields(payload: &mut Option<serde_json::Map<String, Value>>) -> bool {
    let Some(payload) = payload else {
        return false;
    };
    let mut truncated = false;
    for value in payload.values_mut() {
        truncated |= truncate_oversized_value(value);
    }
    truncated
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
