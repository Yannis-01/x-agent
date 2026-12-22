//! 单元的生命周期（按需拉起、空闲退出、重启）与通道上的 JSON-RPC 分发。

use crate::protocol::*;
use crate::registry::PluginRegistry;
use crate::service::{SidecarServiceRouter, validate_grant};
use crate::standard::PERMISSION_EVENT;
use crate::transport::{SidecarReader, SidecarTransport, SidecarWriter};
use external_wire::boundary::{
    self as wire, ActiveNotify, ActiveSession, Direction, FrameError, FrameKind, ParsedFrame,
    ReadFrame, encode_frame,
};
use serde_json::Value;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::poll_fn;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::task::Poll;
use std::time::Duration;
use tokio::sync::{Mutex, Notify, RwLock, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout, timeout_at};

const MAX_EVENT_BUFFER: usize = 4096;
/// 补投时未回执的事件上限，与单元的事件队列容量一致（TS 运行时的 `MAX_QUEUED_EVENTS`）。
const REPLAY_WINDOW: usize = 256;
const MAX_SERVICE_INFLIGHT: usize = 64;
const LOG_TARGET: &str = "codeagent_extension_sidecar";
type PendingMap = HashMap<u64, PendingReply>;
type CallKey = (AbortScope, String);
type CapabilityKey = (String, Option<String>);

struct PendingReply {
    sender: oneshot::Sender<JsonRpcFrame>,
    generation: u64,
    deadline: Instant,
    active: Arc<AtomicBool>,
    callback_plugins: Vec<String>,
}
/// SDK 反向调用按（单元代次, `serviceSeq`）登记：新单元从头编号，与旧单元在途的调用互不相认。
type ServiceKey = (u64, u64);
type ServiceStarts = Vec<(ServiceCall, oneshot::Receiver<()>)>;
struct PendingService {
    call: ServiceCall,
    _cancel: oneshot::Sender<()>,
}

#[derive(Default)]
struct ServicePending {
    by_seq: HashMap<ServiceKey, PendingService>,
    by_call_id: HashMap<(u64, String), Vec<u64>>,
}

impl ServicePending {
    fn take(&mut self, generation: u64, service_seq: u64) -> Option<ServiceCall> {
        let call = self.by_seq.remove(&(generation, service_seq))?.call;
        if let Entry::Occupied(mut entry) =
            self.by_call_id.entry((generation, call.call_id.clone()))
        {
            entry.get_mut().retain(|seq| *seq != service_seq);
            if entry.get().is_empty() {
                entry.remove();
            }
        }
        Some(call)
    }
}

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
    pub restart_backoff_limit: Duration,
    pub crash_window: Duration,
    pub crash_limit: usize,
    pub security_plugin_ids: HashSet<String>,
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
            restart_backoff_limit: Duration::from_secs(60),
            crash_window: Duration::from_secs(600),
            crash_limit: 5,
            security_plugin_ids: HashSet::new(),
            idle_exit: Some(Duration::from_secs(DEFAULT_IDLE_EXIT_SECS)),
        }
    }
}

/// 宿主在每次跨会话边界时核验插件与会话的当前授权。
pub type SessionFilter = dyn Fn(&str, &str) -> bool + Send + Sync;

/// 插件扩展的会话策略：用户级扩展对全部会话可见，项目级扩展只对工作目录位于
/// 项目内的会话可见。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtensionPolicy {
    /// 项目级和项目本地安装所绑定的项目目录；用户级与内置插件是 `None`。
    pub project: Option<PathBuf>,
    /// 插件的安装根目录。
    pub root: PathBuf,
}

/// hook 的受众：全部扩展，或者只有带会话策略的插件扩展。
///
/// session-scoped 桥接上安装的 tool-before、tool-after 与 `permission.ask` 使用
/// [`HookAudience::PluginExtensions`]：旧扩展保持此前不参与这些 hook 的行为。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HookAudience {
    /// 旧扩展与插件扩展都参与。
    All,
    /// 只有带会话策略的插件扩展参与。
    PluginExtensions,
}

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
    call_pending: Mutex<HashMap<CallKey, u64>>,
    service_pending: Mutex<ServicePending>,
    service_router: RwLock<Option<Arc<dyn SidecarServiceRouter>>>,
    load_requests: std::sync::Mutex<Vec<PluginLoadRequest>>,
    /// 登记清单后唤醒等待授权的加载。单元在回复 `plugin/load` 之前发出清单，同一通道上清单先到；
    /// 加载仍按「清单已登记再写授权」处理，不依赖到达顺序。
    manifest_registered: Notify,
    /// 拉起、空闲退出、关停、重启与旧读循环的收尾互斥。
    start_lock: Arc<Mutex<()>>,
    /// 已进入 [`SidecarBridge::request`]、还没结束的调用数；空闲退出前确认为零。
    active_requests: AtomicUsize,
    /// 每次拉起加一；旧进程的读循环结束时据此判断是否还代表当前单元。
    generation: AtomicU64,
    connection: RwLock<Option<Arc<Connection>>>,
    reader_task: Mutex<Option<JoinHandle<()>>>,
    /// 连续拉起失败的次数，达到 `restart_attempts` 后进入 Degraded。
    start_failures: Mutex<usize>,
    crashes: Mutex<VecDeque<Instant>>,
    crash_loop: AtomicBool,
    disabled_plugins: std::sync::RwLock<HashSet<String>>,
    /// 插件扩展的会话策略，按插件 ID 保存。
    extension_policies: std::sync::RwLock<HashMap<String, ExtensionPolicy>>,
    /// 插件扩展的入口白名单：插件 ID 到（入口、安装根目录）。
    extension_entries: std::sync::RwLock<HashMap<String, (String, PathBuf)>>,
    /// 同 ID 并发注册的互斥：先写者的 check_entry 不能读到后写者的入口白名单。
    extension_register_lock: Mutex<()>,
    /// 由安全插件的基础 ID 映射出来的插件扩展 ID。
    runtime_security_ids: std::sync::RwLock<HashSet<String>>,
    /// 重载时新增的旧扩展入口：启动白名单之外的补充，与它一起参与入口校验。
    reloaded_legacy_entries: std::sync::RwLock<HashSet<String>>,
    /// 会话工作目录，由会话创建、恢复、cwd 变更与活跃会话同步写入。
    session_cwd: std::sync::RwLock<HashMap<String, PathBuf>>,
    capabilities: Mutex<HashMap<CapabilityKey, CapabilityReport>>,
    last_activity: Mutex<Instant>,
    open_sessions: Mutex<HashSet<String>>,
    /// 事件标识 `e<纪元>.<序号>`：纪元取桥建立时刻，序号单调递增；回执游标与补投都按它比较先后。
    event_epoch: u128,
    event_sequence: AtomicU64,
    event_buffer: Mutex<VecDeque<EventNotify>>,
    dropped_events: Mutex<EventGaps>,
    /// 各插件确认处理到的事件，跨单元代次保留；只在卸载插件时删除。
    event_cursors: Mutex<HashMap<String, Option<String>>>,
    /// 收到 `event/ack` 时唤醒补投窗口。
    event_acked: Notify,
    last_event_id: Mutex<Option<String>>,
    next_id: Mutex<u64>,
}

struct Connection {
    generation: u64,
    writer: Mutex<Box<dyn SidecarWriter>>,
    closed: watch::Sender<bool>,
}

impl Connection {
    fn close(&self) {
        self.closed.send_replace(true);
    }

    async fn closed(&self) {
        let _ = self.closed.subscribe().wait_for(|closed| *closed).await;
    }

    async fn send(&self, line: &str, deadline: Instant) -> Result<(), SidecarError> {
        tokio::select! {
            biased;
            _ = self.closed() => Err(SidecarError::kind(SidecarErrorKind::WorkerGone)),
            result = timeout_at(deadline, async {
                let mut writer = self.writer.lock().await;
                if *self.closed.borrow() {
                    return Err(SidecarError::kind(SidecarErrorKind::WorkerGone));
                }
                let mut on_failure = IncompleteWrite(Some(self));
                if Instant::now() >= deadline {
                    return Err(write_timeout());
                }
                writer.send(line).await?;
                on_failure.0 = None;
                Ok(())
            }) => match result {
                Ok(result) => result,
                Err(_) => {
                    self.close();
                    Err(write_timeout())
                }
            }
        }
    }

    /// 取消通知只尝试立即写入。writer 忙时直接返回，已开始的写入若未完成则废弃通道。
    async fn try_send(&self, line: &str) -> Result<(), SidecarError> {
        let mut writer = self.writer.try_lock().map_err(|_| write_timeout())?;
        if *self.closed.borrow() {
            return Err(SidecarError::kind(SidecarErrorKind::WorkerGone));
        }
        let mut on_failure = IncompleteWrite(Some(self));
        let mut write = writer.send(line);
        match poll_fn(|cx| Poll::Ready(write.as_mut().poll(cx))).await {
            Poll::Ready(Ok(())) => {
                on_failure.0 = None;
                Ok(())
            }
            Poll::Ready(Err(error)) => Err(error),
            Poll::Pending => Err(write_timeout()),
        }
    }
}

fn write_timeout() -> SidecarError {
    SidecarError::kind(SidecarErrorKind::RequestTimeout).with_detail("channel write timed out")
}

fn plugin_disabled_error() -> SidecarError {
    SidecarError::kind(SidecarErrorKind::WorkerGone)
        .with_detail(wire::CAPABILITY_REASON_PLUGIN_DISABLED)
}

/// 单元对 plugin/unload 的 "not loaded" 回执：重试卸载时按幂等成功处理。
pub(crate) fn is_not_loaded_error(error: &SidecarError) -> bool {
    // 只认单元按 PLUGIN_FAILED 约定回的 "not loaded"；本地 detail 或其他错误码
    // 即使包含同样文字也不能当作幂等成功。
    error
        .json_rpc
        .as_ref()
        .is_some_and(|rpc| rpc.message.contains("not loaded") && rpc.code == wire::PLUGIN_FAILED)
}

/// 插件扩展的基础 ID：`名称@市场`。安全集合按基础 ID 配置。
fn extension_base_id(request: &PluginLoadRequest) -> Option<String> {
    let plugin = request.init.get("plugin")?;
    let name = plugin.get("name")?.as_str()?;
    let marketplace = plugin.get("marketplace")?.as_str()?;
    Some(format!("{name}@{marketplace}"))
}

struct IncompleteWrite<'a>(Option<&'a Connection>);

impl Drop for IncompleteWrite<'_> {
    fn drop(&mut self) {
        if let Some(connection) = self.0 {
            connection.close();
        }
    }
}

type EventGaps = HashMap<String, HashMap<Option<String>, EventTruncated>>;

fn event_session(event: &EventNotify) -> Option<&str> {
    event.payload.as_ref()?.get("sessionID")?.as_str()
}

/// `candidate` 是否位于 `root` 内（含根目录本身）。两边都规范化后比较；无法规范化
/// 时按字面路径比较，失败按拒绝处理。
fn path_within(root: &Path, candidate: &Path) -> bool {
    let root = normalize_absolute(root);
    let candidate = normalize_absolute(candidate);
    candidate == root || candidate.starts_with(&root)
}

/// 规范化绝对路径：能解析符号链接就解析，再去掉 Windows 的 `\\?\` 前缀。
/// 内核扩展子系统只依赖契约、external-wire 与 ecosystem-registry（开发视图 §7），
/// 路径规范化在本地实现，与 ext-assets 的磁盘格式行为保持一致。
pub(crate) fn normalize_absolute(path: &Path) -> PathBuf {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = resolved.to_string_lossy().into_owned();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => resolved,
    }
}

impl RuntimeShared {
    /// 插件扩展的会话策略。
    fn extension_policy(&self, plugin: &str) -> Option<ExtensionPolicy> {
        self.extension_policies
            .read()
            .ok()
            .and_then(|policies| policies.get(plugin).cloned())
    }

    /// 这个插件 ID 是否是带会话策略的插件扩展。
    fn has_extension_policy(&self, plugin: &str) -> bool {
        self.extension_policies
            .read()
            .is_ok_and(|policies| policies.contains_key(plugin))
    }

    /// 是否登记过任何带会话策略的插件扩展。
    fn has_extension_policies(&self) -> bool {
        self.extension_policies
            .read()
            .is_ok_and(|policies| !policies.is_empty())
    }

    /// 插件扩展的入口白名单。
    fn extension_entry(&self, plugin: &str) -> Option<(String, PathBuf)> {
        self.extension_entries
            .read()
            .ok()
            .and_then(|entries| entries.get(plugin).cloned())
    }

    /// 静态安全插件集合与运行期插件扩展的并集。
    fn security_ids(&self) -> HashSet<String> {
        let mut ids = self.policy.security_plugin_ids.clone();
        if let Ok(runtime) = self.runtime_security_ids.read() {
            ids.extend(runtime.iter().cloned());
        }
        ids
    }

    fn allows(&self, plugin: &str, session: &str) -> bool {
        if let Some(policy) = self.extension_policy(plugin) {
            // 用户级与内置插件扩展对全部具体会话可见：会话 cwd 未知时也放行，
            // 工具执行回退到插件安装根目录。项目级扩展必须已知 cwd 且位于项目内。
            let Some(project) = policy.project.as_ref() else {
                return !session.is_empty() && session != "*";
            };
            let cwd = self
                .session_cwd
                .read()
                .ok()
                .and_then(|cwd| cwd.get(session).cloned());
            let Some(cwd) = cwd else {
                return false;
            };
            return path_within(project, &cwd);
        }
        self.sessions
            .as_ref()
            .is_none_or(|check| !session.is_empty() && session != "*" && check(plugin, session))
    }

    fn allows_event(&self, plugin: &str, event: &EventNotify) -> bool {
        self.allows(plugin, event_session(event).unwrap_or_default())
    }

    fn allows_call(&self, call: &ServiceCall) -> bool {
        let session = &call.ctx.session_id;
        if !self.allows(&call.plugin_id, session) {
            return false;
        }
        (self.sessions.is_none() && !self.has_extension_policy(&call.plugin_id))
            || ["sessionID", "sessionId"].iter().all(|field| {
                call.args
                    .get(*field)
                    .is_none_or(|value| value.as_str() == Some(session.as_str()))
            })
    }

    fn allows_registered(&self, requests: &[PluginLoadRequest], session: &str) -> bool {
        if self.sessions.is_none() {
            return requests
                .iter()
                .any(|request| self.allows(&request.plugin_id, session));
        }
        requests.iter().any(|request| {
            if self.has_extension_policy(&request.plugin_id) {
                return self.allows(&request.plugin_id, session);
            }
            self.allows(&request.plugin_id, session)
                && request
                    .grants
                    .iter()
                    .any(|grant| grant.session_ids.iter().any(|id| id == session))
        })
    }

    async fn take_pending(&self, id: u64) -> Option<oneshot::Sender<JsonRpcFrame>> {
        self.pending
            .lock()
            .await
            .remove(&id)
            .map(|entry| entry.sender)
    }

    fn plugin_disabled(&self, plugin_id: &str) -> bool {
        self.disabled_plugins
            .read()
            .map_or(true, |disabled| disabled.contains(plugin_id))
    }

    async fn report_security_unavailable(&self, plugin_id: String) {
        self.report(CapabilityReport {
            reason: "plugin.security_unavailable".to_owned(),
            plugin_id: Some(plugin_id),
            detail: None,
            count: Some(1),
        })
        .await;
    }

    async fn report_wall_clock(&self, plugins: &[String]) {
        for plugin_id in plugins {
            self.report(CapabilityReport {
                reason: wire::REASON_BUDGET_WALL_CLOCK.to_owned(),
                plugin_id: Some(plugin_id.clone()),
                detail: None,
                count: Some(1),
            })
            .await;
        }
    }

    async fn report(&self, mut report: CapabilityReport) {
        let key = (report.reason.clone(), report.plugin_id.clone());
        let mut reports = self.capabilities.lock().await;
        if let Some(previous) = reports.get(&key) {
            report.count = Some(
                previous
                    .count
                    .unwrap_or(1)
                    .saturating_add(report.count.unwrap_or(1))
                    .min(wire::MAX_FRAME_ID),
            );
        }
        reports.insert(key, report);
    }

    async fn record_crash(&self) -> bool {
        let mut crashes = self.crashes.lock().await;
        let now = Instant::now();
        while crashes
            .front()
            .is_some_and(|time| now.duration_since(*time) >= self.policy.crash_window)
        {
            crashes.pop_front();
        }
        crashes.push_back(now);
        if crashes.len() < self.policy.crash_limit.max(1) {
            return false;
        }
        self.crash_loop.store(true, Ordering::Release);
        *self.state.write().await = SidecarState::Degraded;
        self.report(CapabilityReport {
            reason: wire::CAPABILITY_REASON_UNIT_CRASH_LOOP.to_owned(),
            plugin_id: None,
            detail: None,
            count: Some(crashes.len() as u64),
        })
        .await;
        true
    }

    async fn wait_crash_backoff(&self) {
        let now = Instant::now();
        let crashes = self.crashes.lock().await;
        let count = crashes
            .iter()
            .rev()
            .take_while(|time| now.duration_since(**time) < self.policy.crash_window)
            .count();
        if count > 0
            && let Some(last) = crashes.back().copied()
        {
            let factor = 1_u32 << (count - 1).min(31);
            let delay = self
                .policy
                .restart_backoff
                .saturating_mul(factor)
                .min(self.policy.restart_backoff_limit);
            drop(crashes);
            tokio::time::sleep_until(last + delay).await;
        }
    }

    fn degraded_error(&self) -> SidecarError {
        let detail = if self.crash_loop.load(Ordering::Acquire) {
            wire::CAPABILITY_REASON_UNIT_CRASH_LOOP
        } else {
            "sidecar is degraded"
        };
        SidecarError::kind(SidecarErrorKind::WorkerGone).with_detail(detail)
    }

    async fn callback_is_live(&self, call: &ServiceCall, generation: u64) -> bool {
        if !self.current_connection().await.is_ok_and(|connection| {
            connection.generation == generation && !*connection.closed.borrow()
        }) {
            return false;
        }
        let Some(invoke) = &call.ctx.invoke else {
            return true;
        };
        let Ok(id) = invoke.parse::<u64>() else {
            return false;
        };
        self.pending.lock().await.get(&id).is_some_and(|entry| {
            entry.generation == generation
                && entry.active.load(Ordering::Acquire)
                && Instant::now() < entry.deadline
                && entry.callback_plugins.contains(&call.plugin_id)
        })
    }

    async fn fail_pending(&self, mut error: SidecarError) {
        let mut pending = self.pending.lock().await;
        let call_pending = self.call_pending.lock().await;
        let ids: Vec<u64> = pending.keys().copied().collect();
        let json_error = error.json_rpc();
        for id in ids {
            if let Some(entry) = pending.remove(&id)
                && entry
                    .sender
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
        self.send_frame(&method_frame(method, None, params)?, None)
            .await
    }

    async fn current_connection(&self) -> Result<Arc<Connection>, SidecarError> {
        self.connection
            .read()
            .await
            .clone()
            .ok_or_else(|| SidecarError::kind(SidecarErrorKind::WorkerGone))
    }

    async fn send_frame(
        &self,
        frame: &JsonRpcFrame,
        generation: Option<u64>,
    ) -> Result<(), SidecarError> {
        let connection = self.current_connection().await?;
        if generation.is_some_and(|generation| generation != connection.generation) {
            return Err(SidecarError::kind(SidecarErrorKind::WorkerGone));
        }
        let line = encode(frame, self.policy.max_frame_bytes)?;
        connection
            .send(&line, Instant::now() + self.policy.request_timeout)
            .await
    }

    async fn touch(&self) {
        *self.last_activity.lock().await = Instant::now();
    }

    async fn is_ready(&self) -> bool {
        *self.state.read().await == SidecarState::Ready
            && self
                .current_connection()
                .await
                .is_ok_and(|connection| !*connection.closed.borrow())
    }
}

impl Drop for RuntimeShared {
    fn drop(&mut self) {
        if let Some(reader) = self.reader_task.get_mut().take() {
            reader.abort();
        }
    }
}

fn method_frame<T: serde::Serialize>(
    method: &str,
    id: Option<u64>,
    params: &T,
) -> Result<JsonRpcFrame, SidecarError> {
    let params = serde_json::to_value(params).map_err(|error| {
        SidecarError::kind(SidecarErrorKind::Internal).with_detail(error.to_string())
    })?;
    Ok(JsonRpcFrame {
        jsonrpc: "2.0".to_owned(),
        id: id.map(Some),
        method: Some(method.to_owned()),
        params: (!params.is_null()).then_some(params),
        result: None,
        error: None,
    })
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
            service_pending: Mutex::new(ServicePending::default()),
            service_router: RwLock::new(None),
            load_requests: std::sync::Mutex::new(Vec::new()),
            manifest_registered: Notify::new(),
            start_lock: Arc::new(Mutex::new(())),
            active_requests: AtomicUsize::new(0),
            generation: AtomicU64::new(0),
            connection: RwLock::new(None),
            reader_task: Mutex::new(None),
            start_failures: Mutex::new(0),
            crashes: Mutex::new(VecDeque::new()),
            crash_loop: AtomicBool::new(false),
            disabled_plugins: std::sync::RwLock::new(HashSet::new()),
            extension_policies: std::sync::RwLock::new(HashMap::new()),
            extension_entries: std::sync::RwLock::new(HashMap::new()),
            extension_register_lock: Mutex::new(()),
            runtime_security_ids: std::sync::RwLock::new(HashSet::new()),
            reloaded_legacy_entries: std::sync::RwLock::new(HashSet::new()),
            session_cwd: std::sync::RwLock::new(HashMap::new()),
            capabilities: Mutex::new(HashMap::new()),
            last_activity: Mutex::new(Instant::now()),
            open_sessions: Mutex::new(HashSet::new()),
            event_epoch: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_millis())
                .unwrap_or_default(),
            event_sequence: AtomicU64::new(0),
            event_buffer: Mutex::new(VecDeque::new()),
            dropped_events: Mutex::new(HashMap::new()),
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
        let mut requests = self
            .shared
            .load_requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        requests.retain(|existing| existing.plugin_id != request.plugin_id);
        requests.push(request);
        Ok(())
    }

    /// 登记一个插件扩展：保存会话策略与入口白名单，再登记装载请求。单元已经就绪
    /// 时立即装载；装载失败保留登记，等待下一次 reconcile 或单元重启重试。
    pub async fn register_plugin_extension(
        &self,
        request: PluginLoadRequest,
        policy: ExtensionPolicy,
    ) -> Result<(), SidecarError> {
        // 同 ID 并发注册串行化：后写者的白名单不能影响先写者的 check_entry。
        let _register = self.shared.extension_register_lock.lock().await;
        self.check_extension_entry(&policy.root, &request.entry)?;
        let root = policy.root.clone();
        let previous_policy = self.shared.extension_policy(&request.plugin_id);
        let previous_entry = self.shared.extension_entry(&request.plugin_id);
        let previous_security = self
            .shared
            .runtime_security_ids
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&request.plugin_id);
        self.shared
            .disabled_plugins
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&request.plugin_id);
        self.shared
            .extension_policies
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(request.plugin_id.clone(), policy);
        self.shared
            .extension_entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                request.plugin_id.clone(),
                // 白名单保存策略里的安装根目录：入口包含检查以它为准，不依赖请求
                // 里的 directory 与策略一致。
                (request.entry.clone(), root),
            );
        if let Some(base) = extension_base_id(&request)
            && self.shared.policy.security_plugin_ids.contains(&base)
        {
            self.shared
                .runtime_security_ids
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(request.plugin_id.clone());
        }
        let was_disabled = self.shared.plugin_disabled(&request.plugin_id);
        if let Err(error) = self.register_plugin(request.clone()).await {
            if was_disabled {
                self.shared
                    .disabled_plugins
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(request.plugin_id.clone());
            }
            // 恢复登记前的状态：同 ID 重注册失败时不能把先写者的白名单一并清掉。
            if let Some(ref policy) = previous_policy {
                self.shared
                    .extension_policies
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(request.plugin_id.clone(), policy.clone());
            }
            if let Some(ref entry) = previous_entry {
                self.shared
                    .extension_entries
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(request.plugin_id.clone(), entry.clone());
            }
            if previous_security {
                self.shared
                    .runtime_security_ids
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(request.plugin_id.clone());
            } else {
                self.shared
                    .runtime_security_ids
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&request.plugin_id);
            }
            if previous_policy.is_none() {
                self.shared
                    .extension_policies
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&request.plugin_id);
            }
            if previous_entry.is_none() {
                self.shared
                    .extension_entries
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&request.plugin_id);
            }
            return Err(error);
        }
        if self.shared.is_ready().await
            && let Err(error) = self.load_plugin(request).await
        {
            // 登记保留：下一次 reconcile 或单元重启会重新装载。
            return Err(error);
        }
        Ok(())
    }

    /// 注销一个插件扩展。单元就绪且插件已装载时先发送 `plugin/unload`；发送失败
    /// 保留全部本地状态，下一次 reconcile 重试。单元未就绪时只删除本地状态，不
    /// 为了卸载而拉起单元。
    pub async fn unregister_plugin_extension(&self, plugin_id: &str) -> Result<(), SidecarError> {
        let ready = self.shared.is_ready().await;
        let loaded = ready && self.shared.registry.lock().await.contains(plugin_id);
        if loaded {
            let params = PluginUnloadRequest {
                plugin_id: plugin_id.to_owned(),
            };
            let unloaded = self
                .request_now::<PluginUnloadRequest, Value>(
                    METHOD_PLUGIN_UNLOAD,
                    &params,
                    self.shared.policy.request_timeout,
                    None,
                )
                .await;
            // 上一次卸载请求超时但单元侧已经卸载时，重试会收到 "not loaded"：
            // 按幂等成功处理，继续本地清理，避免条目永久卡在 PendingRemove。
            if let Err(error) = unloaded
                && !is_not_loaded_error(&error)
            {
                return Err(error);
            }
        }
        self.shared
            .load_requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|request| request.plugin_id != plugin_id);
        self.shared.event_cursors.lock().await.remove(plugin_id);
        self.shared.dropped_events.lock().await.remove(plugin_id);
        self.shared
            .disabled_plugins
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(plugin_id);
        if let Ok(mut declared) = self.shared.declared_hooks.write() {
            declared.remove(plugin_id);
        }
        let mut capabilities = self.shared.capabilities.lock().await;
        capabilities.retain(|_, report| report.plugin_id.as_deref() != Some(plugin_id));
        drop(capabilities);
        self.shared.registry.lock().await.unload(plugin_id).ok();
        self.clear_extension_state(plugin_id);
        Ok(())
    }

    /// 删除插件扩展的策略、入口白名单与运行期安全标记。
    fn clear_extension_state(&self, plugin_id: &str) {
        self.shared
            .extension_policies
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(plugin_id);
        self.shared
            .extension_entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(plugin_id);
        self.shared
            .runtime_security_ids
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(plugin_id);
    }

    /// 有没有任何已登记的插件（含尚未装载的）。空登记时调用方不应拉起单元，也
    /// 不应为事件缓冲。
    pub fn has_registered_plugins(&self) -> bool {
        self.shared
            .load_requests
            .lock()
            .is_ok_and(|requests| !requests.is_empty())
    }

    /// 插件扩展的安装根目录。
    pub fn plugin_root(&self, plugin_id: &str) -> Option<PathBuf> {
        self.shared
            .extension_policy(plugin_id)
            .map(|policy| policy.root)
    }

    /// 记录会话的工作目录。写入必须先于 `session_opened` 的策略判断。
    pub fn record_session_cwd(&self, session_id: &str, cwd: &Path) {
        let normalized = normalize_absolute(cwd);
        self.shared
            .session_cwd
            .write()
            .ok()
            .map(|mut cwd| cwd.insert(session_id.to_owned(), normalized));
    }

    /// 会话的工作目录；没有记录时返回 `None`。
    pub fn session_cwd(&self, session_id: &str) -> Option<PathBuf> {
        self.shared
            .session_cwd
            .read()
            .ok()
            .and_then(|cwd| cwd.get(session_id).cloned())
    }

    /// 插件扩展声明的工具。session-scoped 桥接只返回带策略的插件扩展工具，
    /// 旧扩展工具保持此前不进入进程级目录的行为。
    pub async fn registered_tools(&self) -> Vec<crate::protocol::PluginTool> {
        let registry = self.shared.registry.lock().await;
        registry
            .sorted()
            .into_iter()
            .filter(|plugin| !self.shared.plugin_disabled(&plugin.plugin_id))
            .filter(|plugin| {
                !self.is_session_scoped() || self.shared.has_extension_policy(&plugin.plugin_id)
            })
            .flat_map(|plugin| {
                plugin.tools.iter().map(|tool| crate::protocol::PluginTool {
                    plugin_id: plugin.plugin_id.clone(),
                    tool: tool.clone(),
                })
            })
            .collect()
    }

    /// 单元未就绪时拉起它、握手并装载登记的插件。返回装载失败的插件；拉起或握手失败时返回错误。
    pub async fn ensure_ready(&self) -> Result<Vec<(String, SidecarError)>, SidecarError> {
        if self.shared.crash_loop.load(Ordering::Acquire) {
            return Err(self.shared.degraded_error());
        }
        if self.shared.is_ready().await {
            return Ok(Vec::new());
        }
        let guard = self.shared.start_lock.clone().lock_owned().await;
        self.reap_closed_connection(None).await;
        match *self.shared.state.read().await {
            SidecarState::Ready => return Ok(Vec::new()),
            SidecarState::Degraded => {
                return Err(self.shared.degraded_error());
            }
            _ => {}
        }
        let bridge = self.clone();
        tokio::spawn(async move {
            let _guard = guard;
            bridge.start_locked().await
        })
        .await
        .map_err(|_| SidecarError::kind(SidecarErrorKind::WorkerGone))?
    }

    async fn start_locked(&self) -> Result<Vec<(String, SidecarError)>, SidecarError> {
        self.shared.wait_crash_backoff().await;
        *self.shared.state.write().await = SidecarState::Starting;
        match self.cold_start().await {
            Ok(failures) => {
                *self.shared.start_failures.lock().await = 0;
                self.shared.touch().await;
                Ok(failures)
            }
            Err(error) => {
                let _ = self.retire_connection().await;
                if self.shared.crash_loop.load(Ordering::Acquire) {
                    return Err(self.shared.degraded_error());
                }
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
        // 没有任何已登记插件时不拉起单元，也不为无目标的事件缓冲。
        if !self.has_registered_plugins() {
            return false;
        }
        if self.is_session_scoped() {
            let requests = self
                .shared
                .load_requests
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !self.shared.allows_registered(&requests, session_id) {
                return false;
            }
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
        self.shared
            .session_cwd
            .write()
            .ok()
            .map(|mut cwd| cwd.remove(session_id));
    }

    /// 会话是否已被 `session_opened` 接纳。用于诊断与回归测试。
    pub async fn is_session_open(&self, session_id: &str) -> bool {
        self.shared.open_sessions.lock().await.contains(session_id)
    }

    /// 登记的授权是上限。每次拉起时取交集，已撤销全部授权的插件跳过装载。
    fn filter_load_request(&self, request: &mut PluginLoadRequest) -> bool {
        if !self.is_session_scoped() {
            return true;
        }
        // 插件扩展的 `["*"]` 只是传输层授权，会话可见性由策略在每次派发时判定。
        if self.shared.has_extension_policy(&request.plugin_id) {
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
        self.retire_connection().await?;
        *self.shared.registry.lock().await = PluginRegistry::default();
        self.connect().await?;
        self.initialize().await?;
        let failures = self.load_registered_plugins().await?;
        self.replay_events().await?;
        Ok(failures)
    }

    async fn load_registered_plugins(&self) -> Result<Vec<(String, SidecarError)>, SidecarError> {
        let requests = self
            .shared
            .load_requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut failures = Vec::new();
        for mut request in requests {
            if self.shared.plugin_disabled(&request.plugin_id)
                || !self.filter_load_request(&mut request)
            {
                continue;
            }
            match self.load_now(&request).await {
                Ok(_) => self.restore_event_cursor(&request.plugin_id).await,
                Err(error)
                    if matches!(
                        error.kind,
                        SidecarErrorKind::WorkerGone | SidecarErrorKind::TransportUnavailable
                    ) =>
                {
                    return Err(error);
                }
                Err(error) => {
                    if *self.shared.current_connection().await?.closed.borrow() {
                        return Err(error);
                    }
                    let _ = self.shared.registry.lock().await.unload(&request.plugin_id);
                    self.shared
                        .report(CapabilityReport {
                            reason: wire::REASON_PLUGIN_FAILED.to_owned(),
                            plugin_id: Some(request.plugin_id.clone()),
                            detail: None,
                            count: Some(1),
                        })
                        .await;
                    if self.is_security_plugin(&request.plugin_id) {
                        self.shared
                            .report_security_unavailable(request.plugin_id.clone())
                            .await;
                    }
                    tracing::warn!(
                        target: LOG_TARGET,
                        {
                            "plugin.id" = request.plugin_id.as_str(),
                            "error.type" = ?error.kind,
                            "rpc.error_code" = error.json_rpc.as_deref().map(|rpc| rpc.code),
                            "rpc.reason_code" = error.registered_reason(),
                        },
                        "CodeAgent extension load failed"
                    );
                    failures.push((request.plugin_id, error));
                }
            }
        }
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
        let _ = self.retire_connection().await;
        *self.shared.state.write().await = SidecarState::Stopped;
        true
    }

    async fn idle_for(&self, idle: Duration) -> bool {
        self.shared.is_ready().await
            && self.idle_now().await
            && self.shared.last_activity.lock().await.elapsed() >= idle
    }

    async fn idle_now(&self) -> bool {
        let mut sessions = self.shared.open_sessions.lock().await;
        if self.is_session_scoped() {
            let requests = self
                .shared
                .load_requests
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sessions.retain(|session| self.shared.allows_registered(&requests, session));
        }
        self.shared.active_requests.load(Ordering::SeqCst) == 0
            && self.shared.pending.lock().await.is_empty()
            && self.shared.service_pending.lock().await.by_seq.is_empty()
            && sessions.is_empty()
    }

    async fn retire_connection(&self) -> Result<(), SidecarError> {
        if let Some(connection) = self.shared.connection.write().await.take() {
            connection.close();
        }
        if let Some(reader) = self.shared.reader_task.lock().await.take() {
            reader.abort();
            let _ = reader.await;
        }
        self.shared
            .fail_pending(SidecarError::kind(SidecarErrorKind::WorkerGone))
            .await;
        *self.shared.service_pending.lock().await = ServicePending::default();
        self.shared.transport.shutdown().await
    }

    async fn reap_closed_connection(&self, generation: Option<u64>) {
        if !self
            .shared
            .current_connection()
            .await
            .is_ok_and(|connection| {
                *connection.closed.borrow()
                    && generation.is_none_or(|generation| generation == connection.generation)
            })
        {
            return;
        }
        let previous = *self.shared.state.read().await;
        let degraded = previous == SidecarState::Degraded
            || (previous == SidecarState::Ready && self.shared.record_crash().await);
        if !degraded {
            *self.shared.state.write().await = SidecarState::Stopping;
        }
        let _ = self.retire_connection().await;
        if !degraded {
            *self.shared.state.write().await = SidecarState::Stopped;
        }
    }

    async fn connect(&self) -> Result<(), SidecarError> {
        let (reader, writer) = self.shared.transport.connect().await?;
        let connection = Arc::new(Connection {
            generation: self.shared.generation.fetch_add(1, Ordering::AcqRel) + 1,
            writer: Mutex::new(writer),
            closed: watch::channel(false).0,
        });
        *self.shared.connection.write().await = Some(Arc::clone(&connection));
        *self.shared.reader_task.lock().await = Some(tokio::spawn(reader_loop(
            Arc::downgrade(&self.shared),
            connection,
            reader,
        )));
        Ok(())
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
        if let Some((entry, root)) = self.shared.extension_entry(&request.plugin_id) {
            // 请求里的目录必须与登记的安装根目录一致，防止同 ID 并发注册时
            // 先写者借用后写者的白名单。
            if normalize_absolute(Path::new(&request.directory)) != normalize_absolute(&root) {
                return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                    .with_detail("plugin extension directory does not match the policy root"));
            }
            // 插件扩展的入口白名单：即使启动 allowlist 为空也始终校验，注册后入口被
            // 替换成指向根目录外的符号链接时在下一次装载前拒绝。
            if entry != request.entry {
                return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                    .with_detail("plugin extension entry is not allowed"));
            }
            return self.check_extension_entry(&root, &request.entry);
        }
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
        if !self.shared.policy.allowed_entries.is_empty() && !self.entry_allowed(&request.entry) {
            return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                .with_detail("plugin entry is not allowed"));
        }
        Ok(())
    }

    /// 入口在启动白名单里，或者是重载时新增并已登记的旧扩展入口。
    fn entry_allowed(&self, entry: &str) -> bool {
        if self
            .shared
            .policy
            .allowed_entries
            .iter()
            .any(|allowed| allowed.as_ref() == entry)
        {
            return true;
        }
        self.shared
            .reloaded_legacy_entries
            .read()
            .is_ok_and(|entries| entries.contains(entry))
    }

    /// 插件扩展的入口必须位于插件安装根目录内，并且是一个普通文件。
    fn check_extension_entry(&self, root: &Path, entry: &str) -> Result<(), SidecarError> {
        let entry = Path::new(entry);
        if !entry.is_absolute() {
            return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                .with_detail("plugin extension entry is not absolute"));
        }
        let normalized = normalize_absolute(entry);
        let root = normalize_absolute(root);
        if normalized != root && !normalized.starts_with(&root) {
            return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                .with_detail("plugin extension entry escapes the plugin root"));
        }
        if !normalized.is_file() {
            return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                .with_detail("plugin extension entry is not a regular file"));
        }
        Ok(())
    }

    pub async fn set_service_router(&self, router: Arc<dyn SidecarServiceRouter>) {
        *self.shared.service_router.write().await = Some(router);
    }

    pub async fn snapshot(&self) -> SidecarSnapshot {
        SidecarSnapshot {
            state: *self.shared.state.read().await,
            plugins: self
                .shared
                .registry
                .lock()
                .await
                .plugin_ids()
                .into_iter()
                .filter(|id| !self.shared.plugin_disabled(id))
                .collect(),
            inflight: self.shared.pending.lock().await.len(),
            last_event_id: self.shared.last_event_id.lock().await.clone(),
        }
    }

    /// 已登记（尚未装载）的插件 ID，按字典序返回。单元未启动时
    /// `snapshot().plugins` 为空，但旧扩展与插件扩展已经在登记表中。
    pub async fn registered_plugin_ids(&self) -> Vec<String> {
        let requests = self
            .shared
            .load_requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut ids: Vec<_> = requests
            .iter()
            .map(|request| request.plugin_id.clone())
            .collect();
        ids.sort();
        ids
    }

    /// 更新已登记插件的初始活跃会话；单元在线时立即下发 `$/active`。
    pub async fn set_active(&self, active: Option<ActiveSession>) -> Result<(), SidecarError> {
        if let Some(active) = &active {
            self.record_session_cwd(&active.session_id, Path::new(&active.cwd));
        }
        let value = serde_json::to_value(&active).map_err(|error| {
            SidecarError::kind(SidecarErrorKind::Internal).with_detail(error.to_string())
        })?;
        let plugin_ids = {
            let mut requests = self.shared.load_requests.lock().map_err(|error| {
                SidecarError::kind(SidecarErrorKind::Internal).with_detail(error.to_string())
            })?;
            for request in requests.iter_mut() {
                // 插件扩展由 `set_extension_active` 用未过滤的活跃会话更新。
                if !self.shared.has_extension_policy(&request.plugin_id) {
                    request.init.insert("active".to_owned(), value.clone());
                }
            }
            requests
                .iter()
                .filter(|request| !self.shared.has_extension_policy(&request.plugin_id))
                .map(|request| request.plugin_id.clone())
                .collect::<Vec<_>>()
        };
        if *self.shared.state.read().await == SidecarState::Ready {
            for plugin_id in plugin_ids {
                self.notify_active(&plugin_id, active.clone()).await?;
            }
        }
        Ok(())
    }

    /// 更新插件扩展的活跃会话。接收未经 workspace 过滤的活跃会话：会话可见性由
    /// 每个插件扩展自己的策略决定，`active = None` 时向全部插件扩展发送清空通知。
    pub async fn set_extension_active(
        &self,
        active: Option<ActiveSession>,
    ) -> Result<(), SidecarError> {
        if let Some(active) = &active {
            self.record_session_cwd(&active.session_id, Path::new(&active.cwd));
        }
        let value = serde_json::to_value(&active).map_err(|error| {
            SidecarError::kind(SidecarErrorKind::Internal).with_detail(error.to_string())
        })?;
        let plugin_ids: Vec<String> = {
            let mut requests = self.shared.load_requests.lock().map_err(|error| {
                SidecarError::kind(SidecarErrorKind::Internal).with_detail(error.to_string())
            })?;
            let mut ids = Vec::new();
            for request in requests.iter_mut() {
                if !self.shared.has_extension_policy(&request.plugin_id) {
                    continue;
                }
                ids.push(request.plugin_id.clone());
                let allowed = active.as_ref().is_none_or(|active| {
                    self.shared.allows(&request.plugin_id, &active.session_id)
                });
                if allowed {
                    request.init.insert("active".to_owned(), value.clone());
                } else {
                    request.init.remove("active");
                }
            }
            ids
        };
        if *self.shared.state.read().await == SidecarState::Ready {
            for plugin_id in plugin_ids {
                let allowed = active
                    .as_ref()
                    .is_none_or(|active| self.shared.allows(&plugin_id, &active.session_id));
                if allowed {
                    self.notify_active(&plugin_id, active.clone()).await?;
                }
            }
        }
        Ok(())
    }

    /// 向在线单元下发协议自身的 `$/active` 通知；单元不把它交给插件事件监听器。
    pub async fn notify_active(
        &self,
        plugin_id: &str,
        active: Option<ActiveSession>,
    ) -> Result<(), SidecarError> {
        self.shared
            .send_notification(
                wire::DOLLAR_ACTIVE,
                &ActiveNotify {
                    plugin_id: plugin_id.to_owned(),
                    active,
                },
            )
            .await
    }

    pub async fn capability_reports(&self) -> Vec<CapabilityReport> {
        let mut reports: Vec<_> = self
            .shared
            .capabilities
            .lock()
            .await
            .values()
            .cloned()
            .collect();
        reports.sort_by(|left, right| {
            (&left.reason, &left.plugin_id).cmp(&(&right.reason, &right.plugin_id))
        });
        reports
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
        // 工具目录在进程内共享；session-scoped 桥接只有插件扩展工具进入目录。
        self.registered_tools().await
    }

    /// 在运行中的单元里装载一个插件，并登记它，单元重新拉起后照样装载。
    pub async fn load_plugin(
        &self,
        request: PluginLoadRequest,
    ) -> Result<PluginLoadResponse, SidecarError> {
        self.check_entry(&request)?;
        self.ensure_ready().await?;
        let response = self.load_now(&request).await?;
        let mut requests = self
            .shared
            .load_requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        requests.retain(|existing| existing.plugin_id != request.plugin_id);
        requests.push(request);
        Ok(response)
    }

    async fn load_now(
        &self,
        request: &PluginLoadRequest,
    ) -> Result<PluginLoadResponse, SidecarError> {
        if self.shared.plugin_disabled(&request.plugin_id) {
            return Err(plugin_disabled_error());
        }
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
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|request| request.plugin_id != plugin_id);
        self.shared.event_cursors.lock().await.remove(plugin_id);
        self.shared.dropped_events.lock().await.remove(plugin_id);
        self.shared
            .disabled_plugins
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(plugin_id);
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
    pub async fn register_legacy_entry(
        &self,
        request: PluginLoadRequest,
    ) -> Result<(), SidecarError> {
        let entry = request.entry.clone();
        self.shared
            .reloaded_legacy_entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(entry.clone());
        if let Err(error) = self.register_plugin(request.clone()).await {
            self.forget_reloaded_entry(&entry);
            return Err(error);
        }
        if self.shared.is_ready().await
            && let Err(error) = self.load_plugin(request).await
        {
            // 登记保留：下一次 reconcile 或单元重启会重新装载。
            return Err(error);
        }
        Ok(())
    }

    fn forget_reloaded_entry(&self, entry: &str) {
        self.shared
            .reloaded_legacy_entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(entry);
    }

    /// 重载时注销一个消失的旧扩展。单元就绪且插件已装载时先发送 `plugin/unload`；
    /// 单元未就绪时只删除本地状态，不为了卸载而拉起单元。旧扩展没有策略，
    /// 这里不触碰插件扩展的策略与入口白名单。
    pub async fn unregister_legacy_extension(&self, plugin_id: &str) -> Result<(), SidecarError> {
        let ready = self.shared.is_ready().await;
        let loaded = ready && self.shared.registry.lock().await.contains(plugin_id);
        let entry = self
            .shared
            .load_requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|request| request.plugin_id == plugin_id)
            .map(|request| request.entry.clone());
        if loaded {
            let params = PluginUnloadRequest {
                plugin_id: plugin_id.to_owned(),
            };
            let unloaded = self
                .request_now::<PluginUnloadRequest, Value>(
                    METHOD_PLUGIN_UNLOAD,
                    &params,
                    self.shared.policy.request_timeout,
                    None,
                )
                .await;
            // 上一次卸载请求超时但单元侧已经卸载时，重试会收到 "not loaded"：
            // 按幂等成功处理，继续本地清理。
            if let Err(error) = unloaded
                && !is_not_loaded_error(&error)
            {
                return Err(error);
            }
        }
        if let Some(entry) = entry {
            self.forget_reloaded_entry(&entry);
        }
        self.shared
            .load_requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|request| request.plugin_id != plugin_id);
        self.shared.event_cursors.lock().await.remove(plugin_id);
        self.shared.dropped_events.lock().await.remove(plugin_id);
        self.shared
            .disabled_plugins
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(plugin_id);
        if let Ok(mut declared) = self.shared.declared_hooks.write() {
            declared.remove(plugin_id);
        }
        let mut capabilities = self.shared.capabilities.lock().await;
        capabilities.retain(|_, report| report.plugin_id.as_deref() != Some(plugin_id));
        drop(capabilities);
        self.shared.registry.lock().await.unload(plugin_id).ok();
        Ok(())
    }
    pub fn listens(&self, event: &str, phase: HookPhase) -> bool {
        self.listens_for_session(event, phase, "", HookAudience::All)
    }

    pub fn listens_for_session(
        &self,
        event: &str,
        phase: HookPhase,
        session_id: &str,
        audience: HookAudience,
    ) -> bool {
        self.shared.declared_hooks.read().is_ok_and(|declared| {
            declared.iter().any(|(plugin, hooks)| {
                self.in_audience(plugin, audience)
                    && self.shared.allows(plugin, session_id)
                    && hooks.iter().any(|(declared_event, declared_phase)| {
                        declared_event == event && *declared_phase == phase
                    })
            })
        })
    }

    /// 这个插件是否属于当前受众。
    fn in_audience(&self, plugin_id: &str, audience: HookAudience) -> bool {
        match audience {
            HookAudience::All => true,
            HookAudience::PluginExtensions => self.shared.has_extension_policy(plugin_id),
        }
    }

    /// 插件是否属于当前 hook 受众。派发 batch 与 listener 发现都必须用它过滤。
    pub fn plugin_in_audience(&self, plugin_id: &str, audience: HookAudience) -> bool {
        self.in_audience(plugin_id, audience)
    }

    pub fn is_security_plugin(&self, id: &str) -> bool {
        self.shared.security_ids().contains(id)
    }

    pub fn has_security_plugins_for_session(
        &self,
        session_id: &str,
        audience: HookAudience,
    ) -> bool {
        self.shared
            .security_ids()
            .iter()
            .any(|id| self.in_audience(id, audience) && self.shared.allows(id, session_id))
    }

    pub fn is_plugin_disabled(&self, plugin_id: &str) -> bool {
        self.shared.plugin_disabled(plugin_id)
    }

    pub fn allows_plugin_for_session(&self, plugin_id: &str, session_id: &str) -> bool {
        self.shared.allows(plugin_id, session_id)
    }

    pub fn has_plugins_without_manifest(&self) -> bool {
        self.plugins_without_manifest(None, HookAudience::All)
    }

    pub fn has_plugins_without_manifest_for_session(
        &self,
        session_id: &str,
        audience: HookAudience,
    ) -> bool {
        self.plugins_without_manifest(Some(session_id), audience)
    }

    fn plugins_without_manifest(&self, session_id: Option<&str>, audience: HookAudience) -> bool {
        let Ok(declared) = self.shared.declared_hooks.read() else {
            return true;
        };
        self.shared.load_requests.lock().map_or(true, |requests| {
            requests.iter().any(|request| {
                self.in_audience(&request.plugin_id, audience)
                    && session_id
                        .is_none_or(|session| self.shared.allows(&request.plugin_id, session))
                    && !declared.contains_key(&request.plugin_id)
                    && !self.shared.plugin_disabled(&request.plugin_id)
            })
        })
    }

    pub fn has_security_plugins_without_manifest_for_session(
        &self,
        session_id: &str,
        audience: HookAudience,
    ) -> bool {
        let Ok(declared) = self.shared.declared_hooks.read() else {
            return true;
        };
        self.shared.security_ids().iter().any(|id| {
            self.in_audience(id, audience)
                && self.shared.allows(id, session_id)
                && !declared.contains_key(id)
        })
    }

    pub async fn ensure_security_plugins_ready_for_session(
        &self,
        session_id: &str,
        audience: HookAudience,
    ) -> Result<(), SidecarError> {
        if let Err(error) = self.ensure_ready().await {
            for id in self.shared.security_ids() {
                if !self.in_audience(&id, audience) || !self.shared.allows(&id, session_id) {
                    continue;
                }
                self.shared.report_security_unavailable(id.clone()).await;
            }
            return Err(error);
        }
        let unavailable: Vec<_> = {
            let registry = self.shared.registry.lock().await;
            self.shared
                .security_ids()
                .iter()
                .filter(|id| {
                    self.in_audience(id, audience)
                        && self.shared.allows(id, session_id)
                        && !registry.contains(id)
                })
                .cloned()
                .collect()
        };
        if unavailable.is_empty() {
            return Ok(());
        }
        for id in unavailable {
            self.shared.report_security_unavailable(id).await;
        }
        Err(SidecarError::kind(SidecarErrorKind::WorkerGone).with_detail("安全类插件不可用"))
    }

    /// 返回声明了指定 hook 的插件标识，无需拉起单元。
    pub fn hook_listeners(&self, event: &str, phase: HookPhase) -> Vec<String> {
        let mut listeners = self.declared_hook_listeners(event, phase, HookAudience::All);
        listeners.retain(|plugin_id| !self.shared.plugin_disabled(plugin_id));
        listeners
    }

    pub fn declared_hook_listeners(
        &self,
        event: &str,
        phase: HookPhase,
        audience: HookAudience,
    ) -> Vec<String> {
        let Ok(declared) = self.shared.declared_hooks.read() else {
            return Vec::new();
        };
        declared
            .iter()
            .filter(|(plugin_id, _)| self.in_audience(plugin_id, audience))
            .filter(|(_, hooks)| {
                hooks
                    .iter()
                    .any(|(name, declared_phase)| name == event && *declared_phase == phase)
            })
            .map(|(plugin_id, _)| plugin_id.clone())
            .collect()
    }

    pub async fn invoke(
        &self,
        mut request: HookInvokeRequest,
    ) -> Result<HookInvokeResponse, SidecarError> {
        if request.batch.is_empty() {
            return Err(
                SidecarError::kind(SidecarErrorKind::WorkerGone).with_detail("no loaded plugins")
            );
        }
        request
            .batch
            .retain(|id| self.shared.allows(id, &request.ctx.session_id));
        if request.batch.is_empty() {
            return Ok(HookInvokeResponse {
                plugins: Vec::new(),
            });
        }
        request.batch.retain(|id| !self.shared.plugin_disabled(id));
        if request.batch.is_empty() {
            return Err(plugin_disabled_error());
        }
        let _active = self.begin_request().await?;
        if self.is_session_scoped() {
            request
                .batch
                .retain(|id| self.shared.allows(id, &request.ctx.session_id));
            if request.batch.is_empty() {
                return Ok(HookInvokeResponse {
                    plugins: Vec::new(),
                });
            }
        }
        request.batch.retain(|id| !self.shared.plugin_disabled(id));
        if request.batch.is_empty() {
            return Err(plugin_disabled_error());
        }
        if self.is_session_scoped() {
            let registry = self.shared.registry.lock().await;
            request.batch.retain(|id| registry.contains(id));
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
            if self.shared.plugin_disabled(&request.plugin_id) {
                Err(plugin_disabled_error())
            } else if self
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
        // 没有任何已登记插件：不为事件缓冲，也不拉起单元。
        if !self.has_registered_plugins() {
            return Ok(());
        }
        if external_wire::boundary::event(METHOD_EVENT_NOTIFY, &event.r#type).is_none() {
            tracing::warn!(event = %event.r#type, "event.unknown: not registered in x-cordis-events");
            return Ok(());
        }
        // 与补投共用缓冲锁：判在线、写出与入缓冲之间，单元不会从补投切到在线。
        let mut buffer = self.shared.event_buffer.lock().await;
        let online = self.shared.is_ready().await;
        if self.is_session_scoped() || self.shared.has_extension_policies() {
            // 无论有没有旧版 session requirement，都按会话策略计算目标：项目级插件
            // 扩展不得收到项目外会话的事件。离线时尚无清单，只缓冲此刻已登记且获
            // 授权的目标，补投时再次核验；没有目标时不投递、不缓冲。
            let mut targets = if online {
                self.shared.registry.lock().await.plugin_ids()
            } else {
                self.shared
                    .load_requests
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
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
        if let Some(targets) = &mut event.plugin_ids {
            targets.retain(|id| !self.shared.plugin_disabled(id));
            if targets.is_empty() {
                return Ok(());
            }
        }
        *self.shared.last_event_id.lock().await = Some(event.id.clone());
        let mut delivery = event.clone();
        if online
            && delivery.plugin_ids.is_none()
            && self
                .shared
                .disabled_plugins
                .read()
                .map_or(true, |disabled| !disabled.is_empty())
        {
            delivery.plugin_ids = Some(
                self.shared
                    .registry
                    .lock()
                    .await
                    .plugin_ids()
                    .into_iter()
                    .filter(|id| !self.shared.plugin_disabled(id))
                    .collect(),
            );
        }
        if event.truncated && online {
            let all_plugins = self.shared.registry.lock().await.plugin_ids();
            let targets = delivery.plugin_ids.clone().unwrap_or(all_plugins);
            for plugin_id in targets {
                if self.shared.plugin_disabled(&plugin_id)
                    || !self.shared.allows_event(&plugin_id, &event)
                {
                    continue;
                }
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
        let mut sent = if online
            && delivery
                .plugin_ids
                .as_ref()
                .is_none_or(|targets| !targets.is_empty())
        {
            self.shared
                .send_notification(METHOD_EVENT_NOTIFY, &delivery)
                .await
        } else {
            Ok(())
        };
        if buffer.len() == MAX_EVENT_BUFFER
            && let Some(dropped) = buffer.pop_front()
        {
            let loaded = self.shared.registry.lock().await.plugin_ids();
            let mut registered: HashSet<_> = self
                .shared
                .load_requests
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .map(|request| request.plugin_id.clone())
                .collect();
            registered.extend(loaded.iter().cloned());
            let session = if self.is_session_scoped() {
                event_session(&dropped).map(str::to_owned)
            } else {
                None
            };
            let cursors = self.shared.event_cursors.lock().await;
            let mut gaps = self.shared.dropped_events.lock().await;
            let targets: HashSet<_> = dropped.plugin_ids.as_ref().map_or_else(
                || registered.clone(),
                |targets| targets.iter().cloned().collect(),
            );
            for plugin_id in targets {
                if self.shared.plugin_disabled(&plugin_id)
                    || !registered.contains(&plugin_id)
                    || !self.shared.allows_event(&plugin_id, &dropped)
                    || cursors
                        .get(&plugin_id)
                        .is_some_and(|cursor| !replay_after_cursor(&dropped.id, cursor))
                {
                    continue;
                }
                let gap = gaps
                    .entry(plugin_id.clone())
                    .or_default()
                    .entry(session.clone())
                    .or_insert_with(|| EventTruncated {
                        plugin_id,
                        cursor: dropped.id.clone(),
                        through: dropped.id.clone(),
                        dropped_count: 0,
                        reason: "queue.overflow".to_owned(),
                    });
                gap.through = dropped.id.clone();
                gap.dropped_count = gap.dropped_count.saturating_add(1).min(wire::MAX_FRAME_ID);
            }
            drop(cursors);
            if online && sent.is_ok() {
                sent = self.flush_event_gaps(&loaded, &gaps).await;
            }
        }
        buffer.push_back(event);
        sent
    }

    /// 缓冲中的事件数。空登记不会缓冲事件，这个值用于诊断与回归测试。
    pub async fn pending_event_count(&self) -> usize {
        self.shared.event_buffer.lock().await.len()
    }

    pub async fn notify_truncated(&self, notification: EventTruncated) -> Result<(), SidecarError> {
        // 单独的游标不携带可信的会话标识。
        if self.is_session_scoped()
            || !self.shared.is_ready().await
            || self.shared.plugin_disabled(&notification.plugin_id)
        {
            return Ok(());
        }
        self.shared
            .send_notification(METHOD_EVENT_TRUNCATED, &notification)
            .await
    }

    pub async fn abort(&self, scope: AbortScope, call_id: &str) -> Result<(), SidecarError> {
        if !self.shared.is_ready().await {
            return Ok(());
        }
        match scope {
            AbortScope::Hook | AbortScope::Tool => {
                let connection = self.shared.current_connection().await?;
                let mut pending = self.shared.pending.lock().await;
                let mut calls = self.shared.call_pending.lock().await;
                let key = (scope, call_id.to_owned());
                let Some(id) = calls.get(&key).copied() else {
                    return Ok(());
                };
                if !pending
                    .get(&id)
                    .is_some_and(|entry| entry.generation == connection.generation)
                {
                    return Ok(());
                }
                calls.remove(&key);
                let entry = pending.remove(&id).expect("已确认在途请求");
                drop(calls);
                drop(pending);
                let _ = entry.sender.send(JsonRpcFrame::error_reply(
                    Some(id),
                    wire::STALE,
                    "调用已取消",
                    wire::REASON_FRAME_STALE,
                ));
                let params = AbortRequest {
                    call_id: key.1,
                    request_id: id,
                    scope,
                };
                let line = encode(
                    &method_frame(METHOD_SIGNAL_ABORT, None, &params)?,
                    self.shared.policy.max_frame_bytes,
                )?;
                connection.try_send(&line).await?;
            }
            AbortScope::Sdk => {
                let generation = self.shared.current_connection().await?.generation;
                let mut pending = self.shared.service_pending.lock().await;
                let Some(service_seq) = pending
                    .by_call_id
                    .get(&(generation, call_id.to_owned()))
                    .and_then(|seqs| seqs.last().copied())
                else {
                    return Ok(());
                };
                let call = pending.take(generation, service_seq);
                drop(pending);
                if let Some(call) = call {
                    self.send_service_abort(generation, call).await?;
                }
            }
        }
        Ok(())
    }

    pub async fn abort_service(&self, request_id: u64) -> Result<(), SidecarError> {
        let generation = self.shared.current_connection().await?.generation;
        if let Some(call) = take_service(&self.shared, generation, request_id).await {
            self.send_service_abort(generation, call).await?;
        }
        Ok(())
    }

    async fn send_service_abort(
        &self,
        generation: u64,
        call: ServiceCall,
    ) -> Result<(), SidecarError> {
        let result = service_error(&call, wire::REASON_FRAME_STALE, "SDK 调用已取消");
        send_service_result_for(&self.shared, generation, result).await;
        let params = AbortRequest {
            call_id: call.call_id,
            scope: AbortScope::Sdk,
            request_id: call.service_seq,
        };
        self.shared
            .send_frame(
                &method_frame(METHOD_SIGNAL_ABORT, None, &params)?,
                Some(generation),
            )
            .await
    }

    pub async fn shutdown(self) -> Result<(), SidecarError> {
        let guard = self.shared.start_lock.clone().lock_owned().await;
        tokio::spawn(async move {
            let _guard = guard;
            self.shutdown_locked().await
        })
        .await
        .map_err(|_| SidecarError::kind(SidecarErrorKind::WorkerGone))?
    }

    async fn shutdown_locked(&self) -> Result<(), SidecarError> {
        let result = if self.shared.is_ready().await {
            *self.shared.state.write().await = SidecarState::Stopping;
            self.request_now::<_, Value>(
                METHOD_SHUTDOWN,
                &serde_json::json!({}),
                self.shared.policy.shutdown_timeout,
                None,
            )
            .await
            .map(|_| ())
        } else {
            Ok(())
        };
        let retired = self.retire_connection().await;
        if !self.shared.crash_loop.load(Ordering::Acquire) {
            *self.shared.state.write().await = SidecarState::Stopped;
        }
        retired.and(result)
    }

    pub async fn restart(&self, _reason: RestartReason) -> Result<(), SidecarError> {
        let _guard = self.shared.start_lock.lock().await;
        self.reap_closed_connection(None).await;
        if self.shared.crash_loop.load(Ordering::Acquire) {
            return Err(self.shared.degraded_error());
        }
        *self.shared.state.write().await = SidecarState::Restarting;
        self.retire_connection().await?;
        self.shared.wait_crash_backoff().await;
        let mut backoff = self
            .shared
            .policy
            .restart_backoff
            .min(self.shared.policy.restart_backoff_limit);
        for attempt in 0..self.shared.policy.restart_attempts {
            tokio::time::sleep(backoff).await;
            match self.reconnect_and_reload().await {
                Ok(()) => return Ok(()),
                Err(_) if self.shared.crash_loop.load(Ordering::Acquire) => {
                    return Err(self.shared.degraded_error());
                }
                Err(error)
                    if handshake_rejected(&error)
                        || attempt == self.shared.policy.restart_attempts - 1 =>
                {
                    *self.shared.state.write().await = SidecarState::Degraded;
                    return Err(error);
                }
                Err(_) => {
                    backoff = backoff
                        .saturating_mul(2)
                        .min(self.shared.policy.restart_backoff_limit);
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
        *self.shared.registry.lock().await = PluginRegistry::default();
        self.connect().await?;
        let result = self.reconnect_inner().await;
        if result.is_err() {
            let _ = self.retire_connection().await;
        }
        result
    }

    async fn reconnect_inner(&self) -> Result<(), SidecarError> {
        self.initialize().await?;
        self.load_registered_plugins().await?;
        self.replay_events().await
    }

    /// 补投缓冲里游标之后的事件，并在同一把缓冲锁里切到 Ready：补投期间新到的事件只进缓冲，
    /// 切换之后的事件在线投递，不会落在两者之间。未回执的补投事件到 [`REPLAY_WINDOW`] 条时等回执再发；
    /// 一个请求超时内等不到回执，剩下的事件不再补投，按插件发 `event/truncated`。
    async fn replay_events(&self) -> Result<(), SidecarError> {
        self.replay_events_for(None).await
    }

    async fn replay_events_for(&self, rebuilt_generation: Option<u64>) -> Result<(), SidecarError> {
        let buffer = self.shared.event_buffer.lock().await;
        if let Some(generation) = rebuilt_generation
            && !self
                .shared
                .current_connection()
                .await
                .is_ok_and(|connection| connection.generation == generation)
        {
            return Err(SidecarError::kind(SidecarErrorKind::WorkerGone));
        }
        let loaded = self.shared.registry.lock().await.plugin_ids();
        self.flush_event_gaps(&loaded, &*self.shared.dropped_events.lock().await)
            .await?;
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
            targets.retain(|id| {
                !self.shared.plugin_disabled(id) && self.shared.allows_event(id, event)
            });
            if targets.is_empty() {
                continue;
            }
            outstanding.push_back((event.id.clone(), targets.clone()));
            let mut replayed = event.clone();
            replayed.plugin_ids = Some(targets);
            replayed.replayed = true;
            self.shared
                .send_notification(METHOD_EVENT_NOTIFY, &replayed)
                .await?;
        }
        if let Some(generation) = rebuilt_generation {
            self.shared
                .send_frame(
                    &JsonRpcFrame {
                        jsonrpc: "2.0".to_owned(),
                        method: Some(wire::EVENT_REPLAY_COMPLETE.to_owned()),
                        id: None,
                        params: None,
                        result: None,
                        error: None,
                    },
                    Some(generation),
                )
                .await?;
        }
        let mut state = self.shared.state.write().await;
        if self.shared.crash_loop.load(Ordering::Acquire) {
            return Err(self.shared.degraded_error());
        }
        if *self.shared.current_connection().await?.closed.borrow() {
            return Err(SidecarError::kind(SidecarErrorKind::WorkerGone));
        }
        *state = SidecarState::Ready;
        drop(buffer);
        Ok(())
    }

    async fn flush_event_gaps(
        &self,
        loaded: &[String],
        gaps: &EventGaps,
    ) -> Result<(), SidecarError> {
        for plugin_id in loaded {
            if self.shared.plugin_disabled(plugin_id) {
                continue;
            }
            let Some(by_session) = gaps.get(plugin_id) else {
                continue;
            };
            let mut permitted = by_session.iter().filter_map(|(session, gap)| {
                self.shared
                    .allows(plugin_id, session.as_deref().unwrap_or_default())
                    .then_some(gap)
            });
            if let Some(first) = permitted.next() {
                let mut summary = first.clone();
                for gap in permitted {
                    if event_order(&gap.cursor) < event_order(&summary.cursor) {
                        summary.cursor.clone_from(&gap.cursor);
                    }
                    if event_order(&gap.through) > event_order(&summary.through) {
                        summary.through.clone_from(&gap.through);
                    }
                    summary.dropped_count = summary
                        .dropped_count
                        .saturating_add(gap.dropped_count)
                        .min(wire::MAX_FRAME_ID);
                }
                self.shared
                    .send_notification(METHOD_EVENT_TRUNCATED, &summary)
                    .await?;
            }
        }
        Ok(())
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
                !self.shared.plugin_disabled(plugin_id)
                    && self.shared.allows_event(plugin_id, event)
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
                        !self.shared.plugin_disabled(plugin_id)
                            && registry.get(plugin_id).is_some_and(|plugin| {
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
                        *through = event.id.clone();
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
            workspace: self.shared.policy.workspace.to_string(),
            security_plugin_ids: Some(
                self.shared
                    .policy
                    .security_plugin_ids
                    .iter()
                    .cloned()
                    .collect(),
            ),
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
            .await
            .map_err(|mut error| {
                if let Some(rpc) = &error.json_rpc {
                    error.kind = match rpc.code {
                        wire::PROTOCOL_MISMATCH => SidecarErrorKind::ProtocolMismatch,
                        wire::METHOD_MISSING => SidecarErrorKind::MethodMissing,
                        _ => error.kind,
                    };
                }
                error
            })?;
        let version = value
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if version != PROTOCOL_VERSION {
            return Err(
                SidecarError::kind(SidecarErrorKind::ProtocolMismatch).with_detail(format!(
                    "{}: sidecar speaks {version:?}",
                    wire::REASON_UNIT_PROTOCOL_MISMATCH
                )),
            );
        }
        let result: InitializeResult = serde_json::from_value(value).map_err(|error| {
            SidecarError::kind(SidecarErrorKind::ProtocolMismatch)
                .with_detail(format!("{}: {error}", wire::REASON_UNIT_PROTOCOL_MISMATCH))
        })?;
        // 隔离自检失败（环境变量未过滤）时不能继续使用该单元。
        if !result.isolation.env_filtered {
            return Err(SidecarError::kind(SidecarErrorKind::ProtocolMismatch)
                .with_detail("unit isolation self-check failed: envFiltered=false"));
        }
        let missing = missing_methods(&result.methods);
        if !missing.is_empty() {
            return Err(
                SidecarError::kind(SidecarErrorKind::MethodMissing).with_detail(format!(
                    "{}: {}",
                    wire::REASON_UNIT_METHOD_MISSING,
                    missing.join(", ")
                )),
            );
        }
        let mut adapters = result
            .adapters
            .iter()
            .filter(|adapter| adapter.ecosystem == params.ecosystem);
        if adapters
            .next()
            .is_none_or(|adapter| adapter.status == AdapterStatusKind::Unsupported)
            || adapters.any(|adapter| adapter.status == AdapterStatusKind::Unsupported)
        {
            return Err(SidecarError::kind(SidecarErrorKind::AdapterUnsupported)
                .with_detail("codeagent 适配器不可用"));
        }
        Ok(())
    }

    async fn next_request_id(&self) -> u64 {
        let mut next = self.shared.next_id.lock().await;
        let id = *next;
        *next = next.saturating_add(1);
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
        let deadline = Instant::now() + request_timeout;
        if *self.shared.state.read().await == SidecarState::Degraded {
            return Err(self.shared.degraded_error());
        }
        let connection = self.shared.current_connection().await?;
        let id = self.next_request_id().await;
        if id > wire::MAX_FRAME_ID {
            return Err(
                SidecarError::kind(SidecarErrorKind::Internal).with_detail("请求编号已耗尽")
            );
        }
        let mut frame = method_frame(method, Some(id), params)?;
        let mut callback_plugins = Vec::new();
        if let Some(params) = frame.params.as_mut() {
            if method == METHOD_HOOK_INVOKE {
                if let Some(batch) = params["batch"].as_array_mut() {
                    batch.retain(|plugin| {
                        plugin
                            .as_str()
                            .is_some_and(|id| !self.shared.plugin_disabled(id))
                    });
                    callback_plugins
                        .extend(batch.iter().filter_map(Value::as_str).map(str::to_owned));
                }
                if callback_plugins.is_empty() {
                    return Err(plugin_disabled_error());
                }
                params["ctx"]["invoke"] = Value::String(id.to_string());
            } else if method == METHOD_TOOL_EXECUTE
                && let Some(plugin) = params["pluginId"].as_str()
            {
                if self.shared.plugin_disabled(plugin) {
                    return Err(plugin_disabled_error());
                }
                callback_plugins.push(plugin.to_owned());
            }
        }
        if !callback_plugins.is_empty()
            && (method == METHOD_TOOL_EXECUTE || !self.shared.security_ids().is_empty())
        {
            let registry = self.shared.registry.lock().await;
            if callback_plugins
                .iter()
                .any(|id| self.shared.security_ids().contains(id) && !registry.contains(id))
            {
                return Err(SidecarError::kind(SidecarErrorKind::WorkerGone)
                    .with_detail("安全类插件不可用"));
            }
            if method == METHOD_TOOL_EXECUTE
                && callback_plugins.iter().any(|id| !registry.contains(id))
            {
                return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                    .with_detail("工具所属插件未加载"));
            }
        }
        let line = encode(&frame, self.shared.policy.max_frame_bytes)?;
        let (sender, receiver) = oneshot::channel();
        // 登记随守卫撤销：正常结束时显式撤销，调用方中途丢弃 future 时由守卫撤销。
        let mut registration = PendingRegistration::new(&self.shared, id);
        let mut pending = self.shared.pending.lock().await;
        if pending.len() >= self.shared.policy.max_inflight {
            return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                .with_detail("too many inflight requests"));
        }
        pending.insert(
            id,
            PendingReply {
                sender,
                generation: connection.generation,
                deadline,
                active: Arc::clone(&registration.active),
                callback_plugins: callback_plugins.clone(),
            },
        );
        if let Some((call_id, scope)) = call_id
            && matches!(scope, AbortScope::Hook | AbortScope::Tool)
        {
            let key = (scope, call_id);
            self.shared
                .call_pending
                .lock()
                .await
                .insert(key.clone(), id);
            registration.call_key = Some(key);
        }
        drop(pending);
        if let Err(error) = connection.send(&line, deadline).await {
            registration.release().await;
            return Err(error);
        }
        if registration.call_key.is_some() {
            registration.sent_on = Some(Arc::clone(&connection));
        }
        let outcome = tokio::select! {
            biased;
            _ = tokio::time::sleep_until(deadline) => Err(()),
            outcome = receiver => Ok(outcome),
            _ = connection.closed() => {
                registration.release().await;
                return Err(SidecarError::kind(SidecarErrorKind::WorkerGone));
            }
        };
        registration.release().await;
        let frame = match outcome {
            Ok(Ok(frame)) => frame,
            Ok(Err(_)) => return Err(SidecarError::kind(SidecarErrorKind::WorkerGone)),
            Err(_) => {
                if method == METHOD_HOOK_INVOKE {
                    self.shared.report_wall_clock(&callback_plugins).await;
                }
                return Err(SidecarError::kind(SidecarErrorKind::RequestTimeout)
                    .with_detail(format!("request {id} timed out")));
            }
        };
        if let Some(error) = frame.error {
            if method == METHOD_HOOK_INVOKE && error.data.code == wire::REASON_BUDGET_WALL_CLOCK {
                self.shared.report_wall_clock(&callback_plugins).await;
            }
            return Err(SidecarError {
                kind: SidecarErrorKind::Internal,
                detail: Some(error.message.clone()),
                json_rpc: Some(Box::new(error)),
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
        SidecarErrorKind::ProtocolMismatch
            | SidecarErrorKind::MethodMissing
            | SidecarErrorKind::AdapterUnsupported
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
    call_key: Option<CallKey>,
    sent_on: Option<Arc<Connection>>,
    armed: bool,
    active: Arc<AtomicBool>,
}

impl PendingRegistration {
    fn new(shared: &Arc<RuntimeShared>, id: u64) -> Self {
        Self {
            shared: Arc::clone(shared),
            id,
            call_key: None,
            sent_on: None,
            armed: true,
            active: Arc::new(AtomicBool::new(true)),
        }
    }

    async fn release(mut self) {
        self.active.store(false, Ordering::Release);
        unregister(
            &self.shared,
            self.id,
            self.call_key.as_ref(),
            self.sent_on.as_deref(),
        )
        .await;
        self.armed = false;
    }
}

impl Drop for PendingRegistration {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
        if !self.armed {
            return;
        }
        let shared = Arc::clone(&self.shared);
        let (id, call_key, sent_on) = (self.id, self.call_key.take(), self.sent_on.take());
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                unregister(&shared, id, call_key.as_ref(), sent_on.as_deref()).await;
            });
        }
    }
}

/// 撤销请求登记。完整发出且仍未配对的调用才在原通道上通知取消。
async fn unregister(
    shared: &RuntimeShared,
    id: u64,
    call_key: Option<&CallKey>,
    sent_on: Option<&Connection>,
) {
    let mut pending = shared.pending.lock().await;
    let Some(key) = call_key else {
        pending.remove(&id);
        return;
    };
    let mut calls = shared.call_pending.lock().await;
    let awaiting_reply = pending.remove(&id).is_some();
    drop(pending);
    if calls.get(key) == Some(&id) {
        calls.remove(key);
    }
    drop(calls);
    if awaiting_reply
        && let Some(connection) = sent_on
        && !*connection.closed.borrow()
    {
        let params = AbortRequest {
            call_id: key.1.clone(),
            scope: key.0,
            request_id: id,
        };
        let line = method_frame(METHOD_SIGNAL_ABORT, None, &params)
            .and_then(|frame| encode(&frame, shared.policy.max_frame_bytes));
        let result = match line {
            Ok(line) => connection.try_send(&line).await,
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            tracing::warn!(kind = ?error.kind, "单元取消通知发送失败");
        }
    }
}

async fn reader_loop(
    shared: Weak<RuntimeShared>,
    connection: Arc<Connection>,
    mut reader: Box<dyn SidecarReader>,
) {
    let mut service_starts = ServiceStarts::new();
    loop {
        let recv = reader.recv();
        tokio::pin!(recv);
        let next = poll_fn(|cx| {
            let frame = recv.as_mut().poll(cx);
            if frame.is_pending()
                && let Some(shared) = shared.upgrade()
            {
                for (call, cancel) in service_starts.drain(..) {
                    tokio::spawn(run_service(
                        Arc::clone(&shared),
                        call,
                        connection.generation,
                        cancel,
                    ));
                }
            }
            frame
        });
        let result = tokio::select! {
            biased;
            _ = connection.closed() => break,
            result = next => result,
        };
        match result {
            Ok(Some(frame)) => {
                let Some(shared) = shared.upgrade() else {
                    return;
                };
                let result = match frame {
                    ReadFrame::Line(line) => {
                        decode_inbound(&shared, &line, connection.generation, &mut service_starts)
                            .await
                    }
                    ReadFrame::Oversized {
                        kind,
                        id,
                        limit_bytes,
                        read_bytes,
                    } => {
                        let reply =
                            JsonRpcFrame::frame_too_large_reply(id, limit_bytes, read_bytes);
                        match kind {
                            FrameKind::Reply => {
                                if let Some(id) = id
                                    && let Some(sender) = shared.take_pending(id).await
                                {
                                    let _ = sender.send(reply);
                                }
                                Ok(())
                            }
                            FrameKind::Request => {
                                shared.send_frame(&reply, Some(connection.generation)).await
                            }
                            FrameKind::Notification | FrameKind::Unknown => Ok(()),
                        }
                    }
                };
                if let Err(error) = result {
                    tracing_sidecar_error(&error);
                }
                // 持续有帧到达时也要及时启动反向服务调用，避免 SDK 回调被饿死。
                for (call, cancel) in service_starts.drain(..) {
                    tokio::spawn(run_service(
                        Arc::clone(&shared),
                        call,
                        connection.generation,
                        cancel,
                    ));
                }
            }
            Ok(None) => break,
            Err(error) => {
                tracing_sidecar_error(&error);
                break;
            }
        }
    }
    connection.close();
    let generation = connection.generation;
    tokio::spawn(async move {
        let Some(shared) = shared.upgrade() else {
            return;
        };
        let _guard = shared.start_lock.clone().lock_owned().await;
        SidecarBridge { shared }
            .reap_closed_connection(Some(generation))
            .await;
    });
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
    tracing::debug!({ "error.type" = ?error.kind }, "单元通道处理失败");
}

async fn decode_inbound(
    shared: &Arc<RuntimeShared>,
    line: &[u8],
    generation: u64,
    service_starts: &mut ServiceStarts,
) -> Result<(), SidecarError> {
    let parsed = match ParsedFrame::parse(line) {
        Ok(parsed) => parsed,
        Err(error) => {
            return shared
                .send_frame(&error.error_reply(), Some(generation))
                .await;
        }
    };
    let frame = match parsed.validate(Direction::UnitToKernel) {
        Ok(frame) => frame,
        Err(error) => {
            if error.kind == FrameKind::Reply
                && let Some(id) = error.id
                && let Some(sender) = shared.take_pending(id).await
            {
                let _ = sender.send(JsonRpcFrame::error_reply(
                    Some(id),
                    error.code,
                    &error.message,
                    error.reason,
                ));
            } else if let Some(mut reply) = error.request_error_reply() {
                if let Some(rpc_error) = reply.error.as_mut() {
                    rpc_error
                        .message
                        .truncate(rpc_error.message.floor_char_boundary(256));
                }
                return shared.send_frame(&reply, Some(generation)).await;
            }
            tracing::warn!(code = error.code, "单元帧未通过协议校验");
            return Ok(());
        }
    };
    if let Some(id) = frame.id {
        if let Some(id) = id {
            if frame.method.is_some() {
                return shared
                    .send_frame(
                        &JsonRpcFrame::error_reply(
                            Some(id),
                            wire::METHOD_NOT_FOUND,
                            "内核未实现该方法",
                            wire::REASON_PROTOCOL_METHOD_NOT_FOUND,
                        ),
                        Some(generation),
                    )
                    .await;
            }
            if let Some(sender) = shared.take_pending(id).await {
                let _ = sender.send(frame);
            }
        } else {
            tracing::warn!(
                code = frame.error.map(|error| error.code),
                "单元报告无法配对的协议错误"
            );
        }
        return Ok(());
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
            let mut gaps = shared.dropped_events.lock().await;
            if let Some(by_session) = gaps.get_mut(&ack.plugin_id) {
                by_session.retain(|_, gap| replay_after_cursor(&gap.through, &cursor));
                if by_session.is_empty() {
                    gaps.remove(&ack.plugin_id);
                }
            }
            drop(gaps);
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
            if let Some(start) = register_service(shared, call, generation).await {
                service_starts.retain_mut(|(_, cancel)| {
                    matches!(cancel.try_recv(), Err(oneshot::error::TryRecvError::Empty))
                });
                service_starts.push(start);
            }
            Ok(())
        }
        METHOD_CAPABILITY => {
            let report: CapabilityReport =
                serde_json::from_value(frame.params.unwrap_or(Value::Null))
                    .map_err(|_| SidecarError::kind(SidecarErrorKind::InvalidRequest))?;
            if report.reason == wire::CAPABILITY_REASON_PLUGIN_DISABLED
                && let Some(plugin_id) = &report.plugin_id
            {
                if shared.security_ids().contains(plugin_id) {
                    shared.report_security_unavailable(plugin_id.clone()).await;
                    degrade_connection(shared, generation).await;
                    return Ok(());
                }
                shared
                    .disabled_plugins
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(plugin_id.clone());
                shared.event_acked.notify_waiters();
            }
            if report.reason == wire::CAPABILITY_REASON_UNIT_CRASH_LOOP {
                stop_crash_loop(shared, generation).await;
            }
            if report.reason == wire::REASON_BUDGET_WALL_CLOCK {
                return Ok(());
            }
            shared.report(report).await;
            Ok(())
        }
        wire::WORKER_REBUILT => {
            let rebuilt: wire::WorkerRebuilt =
                serde_json::from_value(frame.params.unwrap_or(Value::Null))
                    .map_err(|_| SidecarError::kind(SidecarErrorKind::InvalidRequest))?;
            let count_restart = rebuilt
                .plugin_id
                .as_ref()
                .is_none_or(|plugin_id| shared.security_ids().contains(plugin_id));
            reconcile_worker(shared, &rebuilt, generation).await;
            shared
                .report(CapabilityReport {
                    reason: wire::CAPABILITY_REASON_WORKER_REBUILT.to_owned(),
                    plugin_id: rebuilt.plugin_id,
                    detail: None,
                    count: Some(1),
                })
                .await;
            if count_restart && shared.record_crash().await {
                stop_crash_loop(shared, generation).await;
            } else {
                let bridge = SidecarBridge {
                    shared: Arc::clone(shared),
                };
                tokio::spawn(async move {
                    let _guard = bridge.shared.start_lock.lock().await;
                    if let Err(error) = bridge.replay_events_for(Some(generation)).await {
                        tracing_sidecar_error(&error);
                    }
                });
            }
            Ok(())
        }
        METHOD_SIGNAL_ABORT => {
            let params = frame.params.ok_or_else(|| {
                SidecarError::kind(SidecarErrorKind::InvalidRequest)
                    .with_detail("signal/abort requires params")
            })?;
            let abort: AbortRequest = serde_json::from_value(params).map_err(|error| {
                SidecarError::kind(SidecarErrorKind::InvalidRequest).with_detail(error.to_string())
            })?;
            if abort.scope == AbortScope::Sdk {
                service_starts.retain(|(call, _)| call.service_seq != abort.request_id);
                if let Some(call) = take_service(shared, generation, abort.request_id).await {
                    send_service_result_for(
                        shared,
                        generation,
                        service_error(&call, wire::REASON_FRAME_STALE, "SDK 调用已取消"),
                    )
                    .await;
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

async fn stop_crash_loop(shared: &RuntimeShared, generation: u64) {
    shared.crash_loop.store(true, Ordering::Release);
    degrade_connection(shared, generation).await;
}

async fn degrade_connection(shared: &RuntimeShared, generation: u64) {
    *shared.state.write().await = SidecarState::Degraded;
    if let Ok(connection) = shared.current_connection().await
        && connection.generation == generation
    {
        connection.close();
    }
}

async fn reconcile_worker(shared: &RuntimeShared, rebuilt: &wire::WorkerRebuilt, generation: u64) {
    {
        let mut pending = shared.service_pending.lock().await;
        pending.by_seq.retain(|(epoch, _), _| *epoch != generation);
        pending
            .by_call_id
            .retain(|(epoch, _), _| *epoch != generation);
    }
    let removed = {
        let mut registry = shared.registry.lock().await;
        let mut declared = shared
            .declared_hooks
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut removed = Vec::new();
        for plugin_id in registry.plugin_ids() {
            if rebuilt.loaded_plugin_ids.contains(&plugin_id)
                && !rebuilt.failed_plugin_ids.contains(&plugin_id)
            {
                continue;
            }
            let _ = registry.unload(&plugin_id);
            if !shared.security_ids().contains(&plugin_id)
                && declared.get_mut(&plugin_id).is_some_and(|hooks| {
                    hooks.retain(|(event, phase)| {
                        event == PERMISSION_EVENT && *phase == HookPhase::Decide
                    });
                    hooks.is_empty()
                })
            {
                declared.remove(&plugin_id);
            }
            removed.push(plugin_id);
        }
        removed
    };
    for plugin_id in removed {
        if rebuilt.failed_plugin_ids.contains(&plugin_id) {
            shared
                .report(CapabilityReport {
                    reason: wire::REASON_PLUGIN_FAILED.to_owned(),
                    plugin_id: Some(plugin_id.clone()),
                    detail: None,
                    count: Some(1),
                })
                .await;
        }
        if shared.security_ids().contains(&plugin_id) {
            shared.report_security_unavailable(plugin_id).await;
        }
    }
    shared.event_acked.notify_waiters();
}

async fn take_service(
    shared: &RuntimeShared,
    generation: u64,
    request_id: u64,
) -> Option<ServiceCall> {
    shared
        .service_pending
        .lock()
        .await
        .take(generation, request_id)
}

async fn register_service(
    shared: &RuntimeShared,
    call: ServiceCall,
    generation: u64,
) -> Option<(ServiceCall, oneshot::Receiver<()>)> {
    if shared.plugin_disabled(&call.plugin_id) || !shared.callback_is_live(&call, generation).await
    {
        reject_stale_service(shared, &call, generation).await;
        return None;
    }
    let key = (generation, call.service_seq);
    let mut pending = shared.service_pending.lock().await;
    if pending.by_seq.contains_key(&key) {
        return None;
    }
    if pending.by_seq.len() >= MAX_SERVICE_INFLIGHT {
        drop(pending);
        send_service_result_for(
            shared,
            generation,
            service_error(&call, wire::REASON_BUDGET_INFLIGHT, "SDK 调用达到并发上限"),
        )
        .await;
        return None;
    }
    let (cancel, receiver) = oneshot::channel();
    pending
        .by_call_id
        .entry((generation, call.call_id.clone()))
        .or_default()
        .push(call.service_seq);
    pending.by_seq.insert(
        key,
        PendingService {
            call: call.clone(),
            _cancel: cancel,
        },
    );
    Some((call, receiver))
}

async fn run_service(
    shared: Arc<RuntimeShared>,
    call: ServiceCall,
    generation: u64,
    cancel: oneshot::Receiver<()>,
) {
    let outcome = tokio::select! {
        biased;
        _ = cancel => return,
        outcome = timeout(shared.policy.request_timeout, route_service(&shared, &call, generation)) => outcome,
    };
    if take_service(&shared, generation, call.service_seq)
        .await
        .is_none()
    {
        return;
    }
    let result = match outcome {
        Ok(Ok(value)) => ServiceResult {
            service_seq: call.service_seq,
            ok: true,
            value: Some(value),
            error: None,
        },
        Ok(Err(error)) => ServiceResult {
            service_seq: call.service_seq,
            ok: false,
            value: None,
            error: Some(error),
        },
        Err(_) => service_error(&call, wire::REASON_FRAME_STALE, "SDK 调用超时"),
    };
    send_service_result_for(&shared, generation, result).await;
}

async fn route_service(
    shared: &RuntimeShared,
    call: &ServiceCall,
    generation: u64,
) -> Result<Value, ServiceErrorBody> {
    let error = |code: &str, message: &str| ServiceErrorBody {
        code: code.to_owned(),
        message: message.to_owned(),
        detail: None,
    };
    let verify_scope = || {
        if shared.allows_call(call) {
            Ok(())
        } else {
            Err(error(
                "session.out_of_scope",
                "extension outside session scope",
            ))
        }
    };
    let grants = shared
        .registry
        .lock()
        .await
        .get(&call.plugin_id)
        .map(|plugin| plugin.grants.clone())
        .ok_or_else(|| error(wire::REASON_OBJECT_STALE, "插件未加载"))?;
    verify_scope()?;
    validate_grant(call, &grants)?;
    let router = shared
        .service_router
        .read()
        .await
        .clone()
        .ok_or_else(|| error(wire::REASON_SERVICE_NOT_OFFERED, "SDK 路由未挂载"))?;
    if shared.plugin_disabled(&call.plugin_id) || !shared.callback_is_live(call, generation).await {
        return Err(error(wire::REASON_FRAME_STALE, "回调已结束或作废"));
    }
    verify_scope()?;
    let result = router.call(call.clone()).await;
    verify_scope().and(result)
}

async fn reject_stale_service(shared: &RuntimeShared, call: &ServiceCall, generation: u64) {
    shared
        .report(CapabilityReport {
            reason: wire::CAPABILITY_REASON_FRAME_STALE.to_owned(),
            plugin_id: Some(call.plugin_id.clone()),
            count: Some(1),
            detail: None,
        })
        .await;
    send_service_result_for(
        shared,
        generation,
        service_error(call, wire::REASON_FRAME_STALE, "回调已结束或作废"),
    )
    .await;
}

/// 只把结果写给发起调用的那一代单元。
async fn send_service_result_for(shared: &RuntimeShared, generation: u64, result: ServiceResult) {
    if let Ok(frame) = method_frame(METHOD_SERVICE_RESULT, None, &result) {
        let _ = shared.send_frame(&frame, Some(generation)).await;
    }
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

#[cfg(test)]
#[path = "../tests/unit/not_loaded.rs"]
mod not_loaded_tests;
