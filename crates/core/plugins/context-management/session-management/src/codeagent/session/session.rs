//! `session` 插件的业务核心：进程级会话注册表的持有者，以及 `SessionApi` 的实现载体。
//!
//! [`Session`] 经 `Arc<SessionInner>` 共享状态：注册表、转录与元数据端口、事件出口、配置、时钟与
//! 随机源。注册表由读写锁保护，**锁绝不跨 `await` 持有**：临界区内只做同步的查表与改表，涉及
//! 转录的异步步骤在锁释放后进行。
//!
//! [`SessionApi`] 只能有一个实现块，因此本模块的 `impl SessionApi for Session` 是一张转发表：
//! 每个方法逐行转发到归属模块的固有方法（create/open/close、工作目录读写（`get_cwd` /
//! `get_session_cwd` / `change_cwd` / `change_current_cwd` / `get_workspace` / `get_workspace_id` /
//! `get_create_cwd` / `get_session_data_dir`）与 reset 在 `lifecycle.rs`，消息读写与修订仲裁在 `message_api.rs`，
//! 会话列表/详情/存在性判定/导出与跨项目恢复判定在 `queries.rs`，代理式检索在 `search.rs`），实现不写在这里。
//!
//! 锁序恒为"会话写锁 → 注册表锁"：先取会话写锁再短暂持有注册表锁，绝不反过来，也绝不把注册表
//! 锁守卫带过 `await`。

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};

use context_management_contracts::BoxFuture;
use context_management_contracts::session::service::session_meta::SessionMetaService;
use context_management_contracts::session::session::SessionApi;
use context_management_contracts::session::session::SessionCloseReason;
use context_management_contracts::session::session::SessionClosedPayload;
use context_management_contracts::session::{
    AppendMessageError, CloseReport, CreateSessionParams, CrossProjectResumeResult,
    DeleteMessageError, ExportResponse, ForkError, ForkOptions, ForkOutcome, InsertMessageError,
    ListSessionsParams, Message, MessageId, MessageRange, MessageRevision, MessageView,
    MessageWriteError, ParentType, ReplaceMessageError, ResetMessagesError, RewindMessageError,
    SessionDirectory, SessionError, SessionHandle, SessionInfo, SessionLogEntry, SessionResponse,
};
use context_management_contracts::transcript::list_facts::TranscriptListFactsService;
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::transcript::{AppendReceipt, TranscriptError};
use core_contracts::{CancellationToken, SessionId, WorkspaceId};
use tokio::sync::Mutex;

use super::config::SessionConfig;
use super::events::SessionEventSink;
use super::ids;
use super::message_api::is_locked;
use super::registry::{Registry, SessionEntry};
use super::search::SearchRanker;
use crate::codeagent::transcript::PendingInits;

/// 日志 target。
pub(super) const LOG_TARGET: &str = "codeagent_session";

/// 注册表锁中毒错误的原因。
const REGISTRY_POISONED: &str = "session registry poisoned";

/// 时钟：返回 `(epoch 毫秒, ISO 8601 时间)`。
pub type Clock = Arc<dyn Fn() -> (u64, String) + Send + Sync>;

/// 随机源：返回一个 128 位随机数。
pub type Random = Arc<dyn Fn() -> u128 + Send + Sync>;

/// [`Session`] 的共享状态。
pub(crate) struct SessionInner {
    /// 转录端口。
    pub(crate) transcript: Arc<TranscriptService>,
    /// 待落盘的会话初始化登记表：新建会话只登记 init，磁盘上的转录等第一次真实写入才建。
    pub(crate) pending: PendingInits,
    /// 会话元数据端口：会话列表、详情与导出经它读取标题、标签等元数据。
    pub(crate) meta: Arc<SessionMetaService>,
    /// 生命周期事件出口。
    pub(crate) events: Arc<dyn SessionEventSink>,
    /// 运行配置。
    pub(crate) config: SessionConfig,
    /// 时钟。
    pub(crate) clock: Clock,
    /// 随机源。
    pub(crate) random: Random,
    /// 进程级会话注册表。
    pub(crate) archive_gate: crate::codeagent::session_gate::ArchiveGate,
    pub(crate) registry: RwLock<Registry>,
    /// 代理式检索的排序器，经 [`Session::with_ranker`] 注入；全部克隆共享，未注入时为空。
    pub(crate) ranker: Arc<OnceLock<Arc<dyn SearchRanker>>>,
    /// 列表扫描事实服务：用于判断 metadata 缓存是否覆盖当前转录；未注入时列表逐会话回退。
    pub(crate) list_facts: Arc<OnceLock<Arc<TranscriptListFactsService>>>,
}

/// `session` 插件的核心：进程级会话注册表与 `SessionApi` 的实现；克隆共享同一份状态。
#[derive(Clone)]
pub struct Session {
    pub(crate) inner: Arc<SessionInner>,
}

/// 一次销毁标记的结果：收尾所需的写锁、持久化开关、是否本次新标记与元数据门闩代次。
pub(crate) struct DisposeTicket {
    pub(super) write_lock: Arc<Mutex<()>>,
    pub(super) disable_persistence: bool,
    pub(super) newly_marked: bool,
    pub(super) generation: Option<u64>,
    /// 会话的父会话与形态：条目在发 `closed` 前已从注册表移除，事实随标记一起带走。
    pub(super) parent_session_id: Option<SessionId>,
    pub(super) parent_type: Option<ParentType>,
}

impl Session {
    /// 以给定的端口与配置创建核心；默认时钟取系统时间，默认随机源为 [`ids::new_random`]。
    ///
    /// `pending` 必须与发表 `TranscriptService` 的 [`Transcript`](crate::codeagent::transcript::Transcript)
    /// 把握同一份登记表（`Transcript::pending_inits()`）：会话在创建时把 init 登记进去，转录侧在
    /// 第一次写入时物化它。两者不共享时新会话永远不会落盘。
    pub fn new(
        transcript: Arc<TranscriptService>,
        meta: Arc<SessionMetaService>,
        events: Arc<dyn SessionEventSink>,
        config: SessionConfig,
        pending: PendingInits,
    ) -> Self {
        Self {
            inner: Arc::new(SessionInner {
                transcript,
                pending,
                meta,
                events,
                config,
                clock: Arc::new(|| (ids::now_epoch_ms(), ids::now_iso8601())),
                random: Arc::new(ids::new_random),
                archive_gate: Default::default(),
                registry: RwLock::new(Registry::default()),
                ranker: Arc::new(OnceLock::new()),
                list_facts: Arc::new(OnceLock::new()),
            }),
        }
    }

    /// 替换时钟（测试接缝）；须在 `Session` 被克隆共享之前调用。
    pub fn with_clock(mut self, clock: Clock) -> Self {
        Arc::get_mut(&mut self.inner)
            .expect("session seams are set before the session is shared")
            .clock = clock;
        self
    }

    /// 替换随机源（测试接缝）；须在 `Session` 被克隆共享之前调用。
    pub fn with_random(mut self, random: Random) -> Self {
        Arc::get_mut(&mut self.inner)
            .expect("session seams are set before the session is shared")
            .random = random;
        self
    }

    /// 注入列表扫描事实服务（装配期测试接缝）；未提供时列表逐会话回退。
    pub fn with_list_facts(self, list_facts: Option<Arc<TranscriptListFactsService>>) -> Self {
        if let Some(list_facts) = list_facts {
            let _ = self.inner.list_facts.set(list_facts);
        }
        self
    }

    /// 注入代理式检索的排序器（适配器配置 / 测试接缝）。克隆之间共享：在任一克隆上注入，全部
    /// 克隆（含注入前已有的）都能用，因此可以在 `Session` 被克隆共享之后调用。只生效一次：已有
    /// 排序器时保留先注入的那个，本次注入被忽略，不 panic。
    pub fn with_ranker(self, ranker: Arc<dyn SearchRanker>) -> Self {
        self.inner.ranker.set(ranker).ok();
        self
    }

    /// 运行配置。
    pub fn config(&self) -> &SessionConfig {
        &self.inner.config
    }

    /// 已登记的会话数。
    pub fn active_session_count(&self) -> usize {
        self.read_registry().map_or(0, |registry| registry.len())
    }

    /// 读取时钟一次：`(epoch 毫秒, ISO 8601 时间)`。
    pub(crate) fn now(&self) -> (u64, String) {
        (self.inner.clock)()
    }

    /// dispose 链（D9）：标记 `disposed` → 等会话写锁 → 确认条目仍是本次标记的那个 → `flush`
    /// 转录（失败仅 warn）→ 从注册表移除 → 发射 `closed`。
    ///
    /// 返回是否销毁了一个会话：会话未登记时返回 `false`。已经处于销毁流程中的会话（如上一次
    /// 销毁的调用方被取消）会让重试继续把它收尾；并发的第二次销毁在拿到写锁后看到条目已被移除，
    /// 返回 `false` 而不重复 flush 或重复发射 `closed`。
    /// 标记在首个 `await` 之前完成，并发的消息写入与重复的销毁请求据此看到围栏；随后等待会话
    /// 写锁，让已越过重新查表的消息写入先完成，销毁过程中不再有写入落在转录上。
    /// 清理单个会话的 swap 目录（关闭/删除/归档收尾时调用；JSONL 仍是唯一原始数据来源）。
    pub(crate) fn remove_swap_dir(&self, session_id: &SessionId) {
        let dir = self.inner.config.swap_dir(session_id);
        // 只移除空的会话基目录；仍被 /message 快照流引用的旧 store 实例目录由 Segments Drop 清理，
        // 不能在关闭/删除瞬间递归删除活跃流仍在读取的页文件。
        match std::fs::remove_dir(&dir) {
            Ok(()) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
                ) => {}
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "session_swap_dir_cleanup_failed",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    "error.type" = crate::diagnostics::io_error_type(&error),
                    "session_swap_dir_cleanup_failed"
                );
            }
        }
    }

    /// 插件启动时清理上次进程遗留的 swap 根目录；配置根假设单进程独占。
    pub(crate) fn cleanup_swap_root(&self) {
        let root = self.inner.config.swap_root();
        match std::fs::remove_dir_all(&root) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                agent_telemetry::event!(Warn, "session_swap_root_cleanup_failed");
                tracing::warn!(
                    target: LOG_TARGET,
                    { "error.type" = crate::diagnostics::io_error_type(&error) },
                    "session_swap_root_cleanup_failed"
                );
            }
        }
    }

    pub(crate) async fn dispose(&self, session_id: &SessionId, reason: SessionCloseReason) -> bool {
        // ① 标记 `disposed`，带走写锁、持久化开关、是否新标记与门闩代次；注册表锁随语句块释放。
        let Some(ticket) = self.mark_disposed(session_id) else {
            return false;
        };
        self.finish_dispose(session_id, ticket, reason).await
    }

    pub(crate) async fn finish_dispose(
        &self,
        session_id: &SessionId,
        ticket: DisposeTicket,
        reason: SessionCloseReason,
    ) -> bool {
        let DisposeTicket {
            write_lock,
            disable_persistence,
            newly_marked,
            generation,
            parent_session_id,
            parent_type,
        } = ticket;
        // ② 取会话写锁。首次销毁等待在途写入完成（之后到达的写入看到 `disposed` 或已移除的条目
        //    而被拒绝）；上一次销毁被取消后的重试只在锁空闲时继续收尾，不与进行中的销毁互相等待，
        //    并发的第二次销毁据此立即返回 `false`。
        let _serialized = if newly_marked {
            write_lock.lock().await
        } else {
            match write_lock.try_lock() {
                Ok(guard) => guard,
                Err(_) => return false,
            }
        };
        // ③ 先确认条目仍是本次标记的那个，再 flush：并发的第二次销毁看到条目已不在（或已换成
        //    同 ID 的新会话）就直接收手，不重复 flush、不重复发事件。
        if !self.owns_registered_entry(session_id, &write_lock) {
            return false;
        }
        self.flush_transcript(session_id, disable_persistence).await;
        // ③.5 释放会话写锁后再排空元数据写入：`finish_closing` 要等在途元数据操作归还，
        //      而它们的内部 hook 可能回调会话 API；持锁等待会与这些回调互锁。
        drop(_serialized);
        if let Some(generation) = generation {
            self.inner
                .meta
                .lifecycle
                .finish_closing(session_id, generation)
                .await;
        }
        // ④ 只移除本次标记的那个会话：flush 期间条目被移除或换成同一 ID 的新会话时不动注册表，
        //    也不发射 `closed`。注册表锁中毒时条目留在表里，但此后的任何读写都因中毒失败，
        //    销毁流程照常收尾。
        // 关闭事件的 `cwd` 是关闭时的当前工作目录：必须在移除条目前读取，移除后查不到。
        let cwd = self
            .with_entry(session_id, |entry| entry.context.workspace.cwd.clone())
            .ok()
            .flatten();
        if !self.remove_disposed_entry(session_id, &write_lock) {
            return false;
        }
        // 从未落盘的会话关闭后不留登记：磁盘上没有它的转录，保留登记只会让它在之后的写入里
        // 突然复活成一份文件。
        self.inner.pending.forget(session_id);
        self.remove_swap_dir(session_id);
        // ⑤ 会话写锁已在排空前释放；事件订阅方对同一会话的任何操作都不会撞上这把锁。
        // 工作区只有标识、尚未按 ID 补全 `cwd` 时按 `None` 发出（契约 `SessionClosedPayload.cwd`）。
        self.inner.events.closed(
            session_id,
            SessionClosedPayload {
                cwd,
                reason,
                parent_session_id,
                parent_type,
            },
        );
        true
    }

    /// 销毁一个会话并连带销毁它下面全部已登记的会话：先更深的下级、再直接下级，最后是会话本身。
    ///
    /// 返回会话本身是否被本次调用销毁；会话未登记时返回 `false`。下级的收尾不阻断：并发关闭先把
    /// 某个下级撤掉时它的 `dispose` 返回 `false`，这正是期望的结果。
    pub(super) async fn dispose_tree(
        &self,
        session_id: &SessionId,
        reason: SessionCloseReason,
    ) -> bool {
        match self.close_order(session_id) {
            Ok(descendants) => self.dispose_in_order(descendants, session_id, reason).await,
            Err(_) => false,
        }
    }

    /// 关闭顺序：先全部已登记下级（深层在前），由调用方最后销毁会话本身。
    ///
    /// 只在关闭之前取一次：关闭之后注册表里已经查不到这些下级。会话未登记时返回
    /// `Err(NotFound)`，与关闭本身对未登记会话的答复一致。
    pub(super) fn close_order(
        &self,
        session_id: &SessionId,
    ) -> Result<Vec<SessionId>, SessionError> {
        let registry = self.read_registry()?;
        if registry.get(session_id).is_none() {
            return Err(SessionError::NotFound);
        }
        Ok(registry.descendants(session_id))
    }

    /// 按 `close_order` 给出的顺序销毁：先逐个销毁下级，再销毁会话本身。
    pub(super) async fn dispose_in_order(
        &self,
        descendants: Vec<SessionId>,
        session_id: &SessionId,
        reason: SessionCloseReason,
    ) -> bool {
        for descendant in descendants {
            self.dispose(&descendant, reason).await;
        }
        self.dispose(session_id, reason).await
    }

    /// 关闭前尽力 flush；禁用持久化的会话跳过，失败只告警、不阻断销毁。
    async fn flush_transcript(&self, session_id: &SessionId, disable_persistence: bool) {
        if disable_persistence {
            return;
        }
        if let Err(error) = self.inner.transcript.api.flush(session_id).await {
            agent_telemetry::event!(
                Warn,
                "session_transcript_flush_failed",
                session_id = session_id.as_str(),
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "error.type" = crate::diagnostics::transcript_error_type(&error),
                "session_transcript_flush_failed"
            );
        }
    }

    /// 只移除本次标记的那个条目；期间被替换/移除时返回 `false`。注册表锁中毒时条目留在表里，
    /// 但此后的读写都因中毒失败，销毁流程照常收尾。
    fn remove_disposed_entry(&self, session_id: &SessionId, write_lock: &Arc<Mutex<()>>) -> bool {
        let Ok(mut registry) = self.write_registry() else {
            return true;
        };
        if !registry
            .get(session_id)
            .is_some_and(|entry| is_locked(entry, write_lock))
        {
            return false;
        }
        registry.remove(session_id);
        true
    }

    /// 注册表里该会话的条目仍是 `write_lock` 所属的那一个（且尚未被移除）。
    fn owns_registered_entry(&self, session_id: &SessionId, write_lock: &Arc<Mutex<()>>) -> bool {
        self.read_registry().is_ok_and(|registry| {
            registry
                .get(session_id)
                .is_some_and(|entry| is_locked(entry, write_lock))
        })
    }

    /// 标记会话为 `disposed`，返回它的写锁、持久化开关与「本次是否新标记」。会话未登记或注册表
    /// 锁中毒时返回 `None`；已经标记过的会话再标记一次返回同样的写锁与开关（`false`），让被取消
    /// 的销毁请求可以重试收尾。
    pub(super) fn mark_disposed(&self, session_id: &SessionId) -> Option<DisposeTicket> {
        let mut registry = self.write_registry().ok()?;
        let entry = registry.get_mut(session_id)?;
        let newly_marked = !entry.disposed;
        entry.disposed = true;
        // 与 `disposed` 同一临界区关闭元数据门闩：检查与置位之间不会插进新的写入许可。
        let generation = self.inner.meta.lifecycle.begin_closing(session_id);
        Some(DisposeTicket {
            write_lock: entry.write_lock.clone(),
            disable_persistence: entry.disable_persistence,
            newly_marked,
            generation,
            parent_session_id: entry.context.parent_session_id.clone(),
            parent_type: entry.parent_type,
        })
    }

    /// 同步登记会话。ID 已登记时不覆盖原条目，返回 `Ok(Some(已登记会话的句柄))`；
    /// 登记成功返回 `Ok(None)`。
    pub(super) fn register(
        &self,
        entry: SessionEntry,
    ) -> Result<Option<SessionHandle>, SessionError> {
        let session_id = entry.context.session_id.clone();
        let mut registry = self.write_registry()?;
        if registry.insert(entry) {
            return Ok(None);
        }
        Ok(handle_of(registry.get(&session_id)))
    }

    /// 已登记会话的句柄，含已进入销毁流程（已标记 `disposed`）的条目；未登记时为 `None`。
    /// `create_session` 的预检据此仍把销毁窗口中的 ID 当作已登记，不让注定失败的请求先销毁旧会话。
    pub(super) fn registered_handle(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<SessionHandle>, SessionError> {
        Ok(handle_of(self.read_registry()?.get(session_id)))
    }

    /// 尚未进入销毁流程的已登记会话的句柄；未登记时为 `None`，已标记 `disposed`（正在销毁、
    /// 即将从注册表移除）时返回 `Err(NotFound)`。
    pub(super) fn registered_live_handle(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<SessionHandle>, SessionError> {
        let registry = self.read_registry()?;
        match registry.get(session_id) {
            Some(entry) if entry.disposed => Err(SessionError::NotFound),
            entry => Ok(handle_of(entry)),
        }
    }

    /// 在读锁内读取已登记会话的条目；会话未登记返回 `Err(NotFound)`。
    pub(super) fn with_entry<R>(
        &self,
        session_id: &SessionId,
        read: impl FnOnce(&SessionEntry) -> R,
    ) -> Result<R, SessionError> {
        let registry = self.read_registry()?;
        let entry = registry.get(session_id).ok_or(SessionError::NotFound)?;
        Ok(read(entry))
    }

    /// 注册表的读锁。
    pub(super) fn read_registry(&self) -> Result<RwLockReadGuard<'_, Registry>, SessionError> {
        self.inner.registry.read().map_err(|_| registry_poisoned())
    }

    /// 注册表的写锁。
    pub(super) fn write_registry(&self) -> Result<RwLockWriteGuard<'_, Registry>, SessionError> {
        self.inner.registry.write().map_err(|_| registry_poisoned())
    }
}

// `SessionApi` 的唯一实现块：每个方法只做一行转发，实现写在归属模块的固有方法里（create/open/
// close/change_cwd/reset 在 `lifecycle.rs`，消息读写在 `message_api.rs`，列表/详情/导出/跨项目恢复
// 判定在 `queries.rs`，代理式检索在 `search.rs`）。新增方法时在归属模块实现后在这里加一行转发。
impl SessionApi for Session {
    fn create_session(
        &self,
        params: CreateSessionParams,
    ) -> BoxFuture<'_, Result<SessionHandle, SessionError>> {
        Box::pin(async move { self.create(params).await })
    }

    fn open_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        cwd: Option<PathBuf>,
        parent_session_id: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<SessionHandle, SessionError>> {
        Box::pin(async move { self.open(session_id, cwd, parent_session_id).await })
    }

    fn get_cwd(&self, session_id: &SessionId) -> Result<PathBuf, SessionError> {
        self.get_cwd(session_id)
    }

    fn get_session_cwd(&self, session_id: &SessionId) -> Result<PathBuf, SessionError> {
        self.get_session_cwd(session_id)
    }

    fn change_cwd(
        &self,
        session_id: &SessionId,
        target_dir: PathBuf,
    ) -> Result<PathBuf, SessionError> {
        self.change_cwd(session_id, target_dir)
    }

    fn change_current_cwd(
        &self,
        session_id: &SessionId,
        target_dir: PathBuf,
    ) -> Result<PathBuf, SessionError> {
        self.change_current_cwd(session_id, target_dir)
    }

    fn get_workspace(&self, session_id: &SessionId) -> Result<SessionDirectory, SessionError> {
        self.get_workspace(session_id)
    }

    fn get_workspace_id(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<WorkspaceId>, SessionError> {
        self.get_workspace_id(session_id)
    }

    fn get_create_cwd(&self, session_id: &SessionId) -> Result<PathBuf, SessionError> {
        self.get_create_cwd(session_id)
    }

    fn get_session_data_dir(&self, session_id: &SessionId) -> Result<PathBuf, SessionError> {
        self.session_data_dir(session_id)
    }

    fn is_persistence_disabled(&self, session_id: &SessionId) -> Result<bool, SessionError> {
        self.is_persistence_disabled(session_id)
    }

    fn close_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        reason: Option<SessionCloseReason>,
    ) -> BoxFuture<'a, Result<CloseReport, SessionError>> {
        Box::pin(async move {
            self.close_with_reason(session_id, reason.unwrap_or_default())
                .await
        })
    }

    fn delete_session<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), SessionError>> {
        Box::pin(async move { self.delete(session_id).await })
    }

    fn reset_messages<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionInfo, ResetMessagesError>> {
        Box::pin(async move { self.reset_messages(session_id).await })
    }

    fn fork_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        options: ForkOptions,
    ) -> BoxFuture<'a, Result<ForkOutcome, ForkError>> {
        Box::pin(async move { self.fork_session_inner(session_id, options).await })
    }

    fn list_children<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<SessionResponse>, ForkError>> {
        Box::pin(async move { self.list_children_inner(session_id).await })
    }

    fn get_session_messages(
        &self,
        session_id: &SessionId,
        revision: Option<&MessageRevision>,
    ) -> Result<MessageView, SessionError> {
        self.messages(session_id, revision)
    }

    fn list_sessions(
        &self,
        params: ListSessionsParams,
    ) -> BoxFuture<'_, Result<Vec<SessionResponse>, SessionError>> {
        Box::pin(async move { self.list_sessions(params).await })
    }

    fn get_session<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionResponse, SessionError>> {
        Box::pin(async move { self.get_session(session_id).await })
    }

    fn get_sub_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        parent_session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionResponse, SessionError>> {
        Box::pin(async move { self.get_sub_session(session_id, parent_session_id).await })
    }

    fn session_exists<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<bool, SessionError>> {
        Box::pin(async move { self.session_exists(session_id).await })
    }

    fn agentic_session_search<'a>(
        &'a self,
        query: &'a str,
        logs: &'a [SessionLogEntry],
        signal: Option<CancellationToken>,
    ) -> BoxFuture<'a, Result<Vec<SessionLogEntry>, SessionError>> {
        Box::pin(async move { self.agentic_session_search(query, logs, signal).await })
    }

    fn check_cross_project_resume(
        &self,
        session_id: &SessionId,
        new_cwd: &Path,
    ) -> Result<CrossProjectResumeResult, SessionError> {
        self.check_cross_project_resume(session_id, new_cwd)
    }

    fn export_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        filename: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ExportResponse, SessionError>> {
        Box::pin(async move { self.export_session(session_id, filename).await })
    }

    fn append_message<'a>(
        &'a self,
        session_id: &'a SessionId,
        message: Message,
        expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, AppendMessageError>> {
        Box::pin(async move {
            self.append_message(session_id, message, expected_revision)
                .await
        })
    }

    fn replace_message<'a>(
        &'a self,
        session_id: &'a SessionId,
        range: MessageRange,
        messages: Vec<Message>,
        expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, ReplaceMessageError>> {
        Box::pin(async move {
            self.replace_message(session_id, range, messages, expected_revision)
                .await
        })
    }

    fn insert_message<'a>(
        &'a self,
        session_id: &'a SessionId,
        before_message_id: Option<MessageId>,
        messages: Vec<Message>,
        expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, InsertMessageError>> {
        Box::pin(async move {
            self.insert_message(session_id, before_message_id, messages, expected_revision)
                .await
        })
    }

    fn delete_message<'a>(
        &'a self,
        session_id: &'a SessionId,
        range: MessageRange,
        expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, DeleteMessageError>> {
        Box::pin(async move {
            self.delete_message(session_id, range, expected_revision)
                .await
        })
    }

    fn rewind_message<'a>(
        &'a self,
        session_id: &'a SessionId,
        message_id: MessageId,
        expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, RewindMessageError>> {
        Box::pin(async move {
            self.rewind_message(session_id, message_id, expected_revision)
                .await
        })
    }
}

/// 转录错误 → 会话错误：删除栅栏映射为 `PersistenceFenced`，其余原样包进 `Transcript`。
pub(crate) fn map_session_error(error: TranscriptError) -> SessionError {
    match error {
        TranscriptError::DeleteFenced { .. } => SessionError::PersistenceFenced,
        other => SessionError::Transcript(other),
    }
}

/// 转录错误 → 消息写入错误：删除栅栏映射为 `PersistenceFenced`，其余原样包进 `Transcript`。
pub(crate) fn map_write_error(error: TranscriptError) -> MessageWriteError {
    match error {
        TranscriptError::DeleteFenced { .. } => MessageWriteError::PersistenceFenced,
        other => MessageWriteError::Transcript(other),
    }
}

/// 会话操作错误 → 消息写入错误：存在性检查失败按会话不存在或持久化错误传递。
pub(crate) fn map_session_write_error(error: SessionError) -> MessageWriteError {
    match error {
        SessionError::NotFound => MessageWriteError::SessionNotFound,
        SessionError::Transcript(error) => map_write_error(error),
        SessionError::PersistenceDisabled => MessageWriteError::PersistenceDisabled,
        SessionError::PersistenceFenced => MessageWriteError::PersistenceFenced,
        other => MessageWriteError::Internal(format!("{other:?}")),
    }
}

/// 由注册表条目生成会话句柄。
fn handle_of(entry: Option<&SessionEntry>) -> Option<SessionHandle> {
    entry.map(|entry| SessionHandle {
        context: entry.context.clone(),
        generation: entry.generation,
    })
}

/// 注册表锁中毒：此前某个持锁的临界区 panic 过。
fn registry_poisoned() -> SessionError {
    agent_telemetry::event!(Warn, "session_registry_poisoned");
    tracing::warn!(target: LOG_TARGET, "session_registry_poisoned");
    SessionError::Internal(REGISTRY_POISONED.into())
}

/// 注册表锁中毒对应的消息写入错误。
pub(super) fn registry_poisoned_write() -> MessageWriteError {
    MessageWriteError::Internal(REGISTRY_POISONED.into())
}
