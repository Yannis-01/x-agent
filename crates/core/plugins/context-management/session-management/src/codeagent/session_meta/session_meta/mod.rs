//! `session-meta` 的核心：元数据事实写入、projection-cache 维护与恢复补 replay。
//!
//! 事实源是转录里的 `MetadataChanged` 事件；内存投影与 `session_meta` 表都是可重建的 cache。
//!
//! - 写入顺序固定为：读取当前投影 → 内部 `change.pre` → 追加 `MetadataChanged` → 事件耐久
//!   提交成功 → 更新内存与表 → 内部 `change.post` → 对外发布一次 `session/updated`。
//! - 「事件提交后的投影更新 + 表落盘」在同一会话写锁内串行，并且只按 transcript 修订顺序
//!   叠加：水位已经越过本次修订时不再写回旧值，出现空洞时先补 replay，因此内存投影、
//!   `session_meta` 行与 checkpoint 始终对应同一修订；`replace_session` 在事务内复核水位，
//!   较旧快照不会把库中较新的投影降级。
//! - 读取优先命中内存投影（一次成功的 reconcile 之前不做转录读取）；投影落后时只从
//!   checkpoint 之后补 replay；投影不存在、版本不兼容或不可信时从事件起点完整重建。
//! - 恢复只做投影，不把旧行重新当成业务写入，也不追加重复事件；恢复结束以内部
//!   `session-management/session-meta/resume` 通知领域插件。
//! - 分叉出来的会话在 `session-management/session/created` 时继承来源会话的元数据：只补缺失的键，每个键走普通写入
//!   管线（`session_meta::fork`）。
//! - SQLite 写失败不会回滚已提交的事实事件：内存投影继续有效，并标记 stale 让下一次恢复
//!   从事件日志重建。
//!
//! 写入默认只许活跃登记的会话（关闭后的写入拿到明确的 `NotActive`）。标签与归档要编辑列表里
//! 的全部会话，其中包括未在本进程打开的会话，所以另有离线写入 [`SessionMeta::set_detached`] /
//! [`SessionMeta::remove_detached`]：事实与 projection-cache 的纪律不变，只是不经门闩，也不在
//! 内存里保留该会话的投影。

mod fork;
mod read;
mod write;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, Weak};

use tokio::sync::Mutex as AsyncMutex;

use context_management_contracts::BoxFuture;
use context_management_contracts::session::session_meta::{
    DeleteSessionMetaParams, META_PROJECTION_VERSION, MetaChangeDecision, MetaChangePayload,
    MetaChangeSource, MetaChangedEntry, MetaCreatePayload, MetaError, MetaKey, MetaReceipt,
    MetaResumeFailure, MetaResumePayload, MetaSnapshot, MetaValue, SessionMetaApi,
    SessionMetaLifecycle, SessionMetaUpdatedPayload, SetSessionMetaParams,
};
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::transcript::transcript::{
    EntryBase, EntryInput, EntryRecord, MetadataChangedEntry, MetadataEventSource, OperationId,
    ReadParams, ReadRange, Revision, TranscriptError, TranscriptTarget,
};
use core_contracts::SessionId;

use super::SESSION_METADATA_PLUGIN;
use super::events::MetaEventPort;
use super::projection::{METADATA_ENTRY_TYPES, project_record};
use super::store::{MetaRow, MetaStore};
use crate::codeagent::session::fork_origin::ForkOrigin;
use crate::codeagent::session_gate::{ActiveSessions, Permit};

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session_meta";

/// 每会话投影缓存与它对应的 checkpoint。
#[derive(Clone, Default)]
struct CacheEntry {
    values: MetaSnapshot,
    checkpoint: MetaCheckpoint,
    /// 本进程已完成一次覆盖 checkpoint 的 reconcile；为真时读取不再访问转录。
    ready: bool,
    /// 投影缓存与内存投影不一致（如表写入失败），下一次恢复必须重试。
    stale: bool,
}

/// 投影缓存的位置与版本。
///
/// `transcript_revision` 是唯一的事实先后依据；`metadata_projection_revision` 只是辅助水位
/// （见 [`MetaCheckpoint::metadata_projection_revision`] 的说明）。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MetaCheckpoint {
    pub transcript_revision: Revision,
    /// 元数据投影的辅助序号：由写入路径在事件落盘前估算，并发下可能重复或跳跃。
    ///
    /// 它不承担排序或唯一性职责——外部排序、冲突判定和"是否追平"都以
    /// [`Self::transcript_revision`] 为准；这里只用于 `expected_metadata_projection_revision`
    /// 这类 best-effort 的乐观校验与诊断。
    pub metadata_projection_revision: u64,
    pub projection_version: u32,
}

type MetaCache = HashMap<SessionId, CacheEntry>;
type CacheRead<'a> = RwLockReadGuard<'a, MetaCache>;

/// 每会话写锁表。锁用弱引用保存：只要还有提交/等待者/清理任务持有 Arc，同一会话就始终
/// 解析到同一把锁；没有持有者时弱引用失效，槽位可安全回收（关闭不再需要墓碑）。
type SessionLocks = HashMap<SessionId, Weak<AsyncMutex<()>>>;

/// reconcile 的安装模式：能不能把结果写回内存投影/表。
#[derive(Clone, Copy)]
enum InstallMode<'a> {
    /// 已持有写许可（提交链路）：安装前再核对代次。
    Permit(&'a Permit),
    /// 读路径：只在能立刻拿到许可时安装，拿不到就只读返回。
    TryAcquire,
    /// 离线写入提交后：会话未在本进程打开，没有代次可核对；只把投影行落表，不驻留内存。
    Detached,
}

/// 时间源：epoch 毫秒。
type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

struct MetaInner {
    transcript: Arc<TranscriptService>,
    store: Arc<dyn MetaStore>,
    events: Arc<dyn MetaEventPort>,
    cache: RwLock<MetaCache>,
    /// 会话写锁。锁只在"提交后的投影更新/恢复重建"期间持有，不跨 append 与内部 hook，
    /// 因此 hook 内再次写入同一会话不会自锁。
    locks: Mutex<SessionLocks>,
    /// 活跃会话门闩：写入要许可，关闭时排空在途许可后再清缓存。
    gate: Arc<ActiveSessions>,
    clock: Clock,
}

/// 会话元数据的进程级门面：投影缓存、projection-cache 与事件都经由同一个 `MetaInner`。
#[derive(Clone)]
pub struct SessionMeta {
    inner: Arc<MetaInner>,
}

/// 一次 reconcile 的结果。
struct Reconciled {
    values: MetaSnapshot,
    checkpoint: MetaCheckpoint,
    rebuilt: bool,
    /// projection-cache 落盘失败（事实事件不受影响）。
    stale: bool,
}

/// 一次提交后的投影更新结果。
struct CacheWrite {
    values: MetaSnapshot,
    checkpoint: MetaCheckpoint,
    /// projection-cache 落盘失败。
    stale: bool,
    /// 本次修订是否真的被叠加进投影：为假表示事件早已被更晚的提交/重建覆盖（或无法安全叠加）。
    applied: bool,
}

impl SessionMeta {
    /// 用给定的转录端口、投影存储与事件端口构造；时间源默认为系统时钟。
    pub fn new(
        transcript: Arc<TranscriptService>,
        store: Arc<dyn MetaStore>,
        events: Arc<dyn MetaEventPort>,
    ) -> Self {
        Self {
            inner: Arc::new(MetaInner {
                transcript,
                store,
                events,
                cache: RwLock::new(HashMap::new()),
                locks: Mutex::new(HashMap::new()),
                gate: Arc::new(ActiveSessions::new()),
                clock: Arc::new(now_millis),
            }),
        }
    }

    /// 替换时间源；只在未共享前生效（`Arc` 已被克隆时保持原时间源）。
    pub fn with_clock(mut self, clock: Clock) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.clock = clock;
        }
        self
    }

    /// 会话创建后调用：投影缓存可以为空（初值必须以 `MetadataChanged` 事实提交），随后交给
    /// `session-management/session-meta/create` 的订阅方写初值。
    ///
    /// 只由**新建**会话的 `session-management/session/created` 触发；恢复走 `on_state_restored`，不会再跑初值
    /// hook（否则每次恢复都会覆盖已持久化的元数据）。
    ///
    /// `created` 带分叉标记时（见 [`ForkOrigin::from_create_params`]），先让新会话继承来源会话
    /// 缺失的元数据，再发布 `session-management/session-meta/create`：初值 hook 读到的是带上继承值的会话，请求里
    /// 显式给出的 `title` / `model` 仍然覆盖继承值。继承失败不阻塞创建。
    pub async fn on_session_created(
        &self,
        session_id: &SessionId,
        params: BTreeMap<String, serde_json::Value>,
    ) {
        if let Some(origin) = ForkOrigin::from_create_params(&params) {
            self.inherit_fork(session_id, &origin, &params).await;
        }
        // 事件是异步投递的：会话可能在 hook 执行前就关闭，此时不再插入空投影（关闭会话不驻留）。
        if self.inner.gate.is_active(session_id)
            && let Ok(mut cache) = self.inner.cache.write()
        {
            cache.entry(session_id.clone()).or_default();
        }
        // 创建请求里的通用 metadata 按对象字段逐项落为 MetadataChanged 事实；写入发生在创建通知的
        // 等待路径内，创建接口返回前就能通过会话查询读到这些字段。
        if let Some(metadata) = params
            .get("metadata")
            .and_then(serde_json::Value::as_object)
        {
            for (name, value) in metadata {
                let write = SetSessionMetaParams {
                    session_id: session_id.clone(),
                    plugin_name: SESSION_METADATA_PLUGIN.to_owned(),
                    name: name.clone(),
                    value: value.clone(),
                    operation_id: None,
                    expected_revision: None,
                    expected_metadata_projection_revision: None,
                };
                if let Err(error) = self.set(write).await {
                    agent_telemetry::event!(
                        Warn,
                        "session_meta_create_metadata_failed",
                        session_id = session_id.as_str(),
                    );
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = session_id.as_str(),
                        field = name.as_str(),
                        "error.type" = crate::diagnostics::meta_error_type(&error),
                        "session_meta_create_metadata_failed"
                    );
                }
            }
        }
        self.inner
            .events
            .create(session_id, MetaCreatePayload { params })
            .await;
    }

    pub async fn on_state_restored(&self, session_id: &SessionId) {
        // 恢复必须重新校验水位：在写锁内清掉 ready，避免与提交后的投影更新交错。
        {
            let lock = self.session_lock(session_id);
            let _guard = lock.lock().await;
            if let Ok(mut cache) = self.inner.cache.write()
                && let Some(entry) = cache.get_mut(session_id)
            {
                entry.ready = false;
            }
        }
        match self
            .reconcile_with(session_id, InstallMode::TryAcquire)
            .await
        {
            Ok(reconciled) => {
                let mut applied: Vec<MetaKey> = reconciled.values.keys().cloned().collect();
                applied.sort();
                self.emit_resume(
                    session_id,
                    applied,
                    Vec::new(),
                    reconciled.rebuilt,
                    reconciled.checkpoint,
                )
                .await;
            }
            Err(error) => self.report_restore_failure(session_id, error).await,
        }
    }

    /// 恢复失败：保留旧 cache，按当前 checkpoint（或空水位）发一次带 failed 的 resume。
    async fn report_restore_failure(&self, session_id: &SessionId, error: MetaError) {
        agent_telemetry::event!(
            Warn,
            "session_meta_restore_failed",
            session_id = session_id.as_str(),
        );
        tracing::warn!(
            target: LOG_TARGET,
            session_id = session_id.as_str(),
            "error.type" = crate::diagnostics::meta_error_type(&error),
            "session_meta_restore_failed"
        );
        let checkpoint = self.checkpoint(session_id).unwrap_or(MetaCheckpoint {
            transcript_revision: 0,
            metadata_projection_revision: 0,
            projection_version: META_PROJECTION_VERSION,
        });
        self.emit_resume(
            session_id,
            Vec::new(),
            vec![MetaResumeFailure {
                plugin_name: String::new(),
                name: String::new(),
                reason: format!("{error:?}"),
            }],
            false,
            checkpoint,
        )
        .await;
    }

    /// 会话关闭时调用：置为关闭中、排空在途写入，然后清内存投影并回收锁槽位。
    ///
    /// 常规路径由 session 在 `finish_dispose` 里同步驱动（`begin_closing` + `finish_closing`）；
    /// 这个方法保留给直接使用 session-meta 的调用方，语义与两条调用一致。
    pub async fn on_session_closed(&self, session_id: &SessionId) {
        let Some(generation) = self.inner.gate.begin_closing(session_id) else {
            return;
        };
        self.finish_closing_impl(session_id, generation).await;
    }

    /// 关闭收尾：排空在途许可 → 会话锁内清投影 → 回收锁槽位 → 删除门闩条目。
    async fn finish_closing_impl(&self, session_id: &SessionId, generation: u64) {
        self.inner.gate.drain(session_id, generation).await;
        let lock = self.session_lock(session_id);
        let guard = lock.lock().await;
        if self.inner.gate.generation(session_id) != Some(generation) {
            // 会话已被重新打开：这次清理由新代次接管，不能清掉它的投影。
            return;
        }
        match self.inner.cache.write() {
            Ok(mut cache) => {
                cache.remove(session_id);
            }
            Err(_) => {
                agent_telemetry::event!(
                    Warn,
                    "session_meta_cache_poisoned",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    "session_meta_cache_poisoned"
                );
            }
        }
        drop(guard);
        // 先放掉本次持有的锁句柄，否则弱引用仍然有效，槽位不会被回收。
        drop(lock);
        self.prune_session_locks();
        self.inner.gate.release(session_id, generation);
    }

    /// 取得某个会话的写锁（按需创建）。所有"提交后的投影更新/恢复重建/关闭清理"都必须持有它。
    ///
    /// 锁表只保存**弱引用**：仍有持有者（提交、等待者、清理）时 `upgrade` 一定成功，因此同一
    /// 会话在任何时刻都只有一把锁；没有持有者时弱引用自然失效，槽位由 [`Self::prune_session_locks`]
    /// 回收，不存在"删表后新建第二把锁"的窗口。
    fn session_lock(&self, session_id: &SessionId) -> Arc<AsyncMutex<()>> {
        let mut locks = self.lock_table();
        if let Some(existing) = locks.get(session_id).and_then(Weak::upgrade) {
            return existing;
        }
        let fresh = Arc::new(AsyncMutex::new(()));
        locks.insert(session_id.clone(), Arc::downgrade(&fresh));
        fresh
    }

    /// 回收已经没有持有者的锁槽位。
    ///
    /// 只删弱引用已失效的条目：还有持有者时删表会让后来的调用者拿到第二把锁，正是要避免的竞态。
    fn prune_session_locks(&self) {
        let mut locks = self.lock_table();
        locks.retain(|_, lock| lock.strong_count() > 0);
    }

    /// 锁表的标准锁；中毒时取回内部数据（锁表本身不承载业务状态，恢复比失败更安全）。
    fn lock_table(&self) -> std::sync::MutexGuard<'_, SessionLocks> {
        match self.inner.locks.lock() {
            Ok(locks) => locks,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// 当前缓存了投影的会话数。
    pub fn cached_sessions(&self) -> usize {
        self.inner
            .cache
            .read()
            .map(|cache| cache.len())
            .unwrap_or(0)
    }

    /// 当前保留的会话锁槽位数（诊断与测试用）。
    pub fn lock_slots(&self) -> usize {
        self.lock_table().len()
    }

    /// 会话当前的 checkpoint；没有投影时返回 `None`。
    pub fn checkpoint(&self, session_id: &SessionId) -> Option<MetaCheckpoint> {
        self.read_cache()
            .ok()
            .and_then(|cache| cache.get(session_id).map(|entry| entry.checkpoint))
    }

    /// 写入一项元数据（AR-SM-10）。
    pub async fn set(&self, params: SetSessionMetaParams) -> Result<MetaReceipt, MetaError> {
        self.commit(
            params.session_id,
            params.plugin_name,
            params.name,
            Some(params.value),
            MetadataEventSource::Set,
            MetaChangeSource::Set,
            params.operation_id,
            params.expected_revision,
            params.expected_metadata_projection_revision,
            false,
        )
        .await
    }

    /// 写入一项元数据，会话未在本进程打开时同样生效（离线写入）。
    pub async fn set_detached(
        &self,
        params: SetSessionMetaParams,
    ) -> Result<MetaReceipt, MetaError> {
        self.commit(
            params.session_id,
            params.plugin_name,
            params.name,
            Some(params.value),
            MetadataEventSource::Set,
            MetaChangeSource::Set,
            params.operation_id,
            params.expected_revision,
            params.expected_metadata_projection_revision,
            true,
        )
        .await
    }

    /// 删除一项元数据：追加墓碑事件，不物理删除事实。
    pub async fn remove(&self, params: DeleteSessionMetaParams) -> Result<MetaReceipt, MetaError> {
        self.commit(
            params.session_id,
            params.plugin_name,
            params.name,
            None,
            MetadataEventSource::Delete,
            MetaChangeSource::Delete,
            params.operation_id,
            params.expected_revision,
            params.expected_metadata_projection_revision,
            false,
        )
        .await
    }

    /// 删除一项元数据，会话未在本进程打开时同样生效（离线写入）。
    pub async fn remove_detached(
        &self,
        params: DeleteSessionMetaParams,
    ) -> Result<MetaReceipt, MetaError> {
        self.commit(
            params.session_id,
            params.plugin_name,
            params.name,
            None,
            MetadataEventSource::Delete,
            MetaChangeSource::Delete,
            params.operation_id,
            params.expected_revision,
            params.expected_metadata_projection_revision,
            true,
        )
        .await
    }

    /// 读取一项元数据；投影未就绪或落后时先补 replay。
    pub async fn get(
        &self,
        session_id: &SessionId,
        plugin_name: &str,
        name: &str,
    ) -> Result<Option<MetaValue>, MetaError> {
        let key = (plugin_name.to_owned(), name.to_owned());
        if let Some(entry) = self.cached_entry(session_id)
            && entry.ready
        {
            return Ok(entry.values.get(&key).cloned());
        }
        let reconciled = self
            .reconcile_with(session_id, InstallMode::TryAcquire)
            .await?;
        Ok(reconciled.values.get(&key).cloned())
    }

    /// 读取整个 KV 快照；投影未就绪或落后时先补 replay。
    pub async fn snapshot(&self, session_id: &SessionId) -> Result<MetaSnapshot, MetaError> {
        if let Some(entry) = self.cached_entry(session_id)
            && entry.ready
        {
            return Ok(entry.values);
        }
        Ok(self
            .reconcile_with(session_id, InstallMode::TryAcquire)
            .await?
            .values)
    }

    /// 删除一个会话的全部投影行与内存投影（整会话删除，由 session-archive 协调）。
    ///
    /// 会先关闭门闩并排空在途写入，因此调用之后该会话视为已关闭：元数据写入返回 `NotActive`，
    /// 读取仍可用（返回空投影）。调用方应把它当作终态删除，不要继续写入。
    pub async fn delete(&self, session_id: &SessionId) -> Result<(), MetaError> {
        // 先关闭门闩并排空在途写入：删除之后不会再有许可内的提交把行写回来。
        let generation = self.inner.gate.begin_closing(session_id);
        if let Some(generation) = generation {
            self.inner.gate.drain(session_id, generation).await;
        }
        // 与写入/恢复互斥：删除之后不会再有旧快照被写回。
        let lock = self.session_lock(session_id);
        let guard = lock.lock().await;
        let session = session_id.clone();
        run_blocking_positional({
            let store = Arc::clone(&self.inner.store);
            move || store.delete_session(&session)
        })
        .await
        .map_err(|reason| persist_error("", reason))?;
        match self.inner.cache.write() {
            Ok(mut cache) => {
                cache.remove(session_id);
            }
            Err(_) => {
                agent_telemetry::event!(
                    Warn,
                    "session_meta_cache_poisoned",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    "session_meta_cache_poisoned"
                );
            }
        }
        drop(guard);
        drop(lock);
        self.prune_session_locks();
        if let Some(generation) = generation {
            self.inner.gate.release(session_id, generation);
        }
        Ok(())
    }

    async fn emit_resume(
        &self,
        session_id: &SessionId,
        applied: Vec<MetaKey>,
        failed: Vec<MetaResumeFailure>,
        rebuilt: bool,
        checkpoint: MetaCheckpoint,
    ) {
        self.inner
            .events
            .resume(
                session_id,
                MetaResumePayload {
                    applied,
                    failed,
                    rebuilt,
                    transcript_revision: checkpoint.transcript_revision,
                    metadata_projection_revision: checkpoint.metadata_projection_revision,
                    projection_version: META_PROJECTION_VERSION,
                },
            )
            .await;
    }

    fn cached_entry(&self, session_id: &SessionId) -> Option<CacheEntry> {
        self.read_cache()
            .ok()
            .and_then(|cache| cache.get(session_id).cloned())
    }

    fn read_cache(&self) -> Result<CacheRead<'_>, ()> {
        self.inner.cache.read().map_err(|_| ())
    }
}

/// 表里的行是否可以作为投影基线：非空、版本一致、且修订为正。
fn rows_are_trusted(rows: &[MetaRow]) -> bool {
    !rows.is_empty()
        && rows.iter().all(|row| {
            row.projection_version == META_PROJECTION_VERSION && row.transcript_revision > 0
        })
}

impl SessionMetaLifecycle for SessionMeta {
    fn session_opened(&self, session_id: &SessionId) -> u64 {
        let generation = self.inner.gate.open(session_id);
        // 新代次从持久化投影重建：先丢掉上一代次的运行时投影，后续由首次读取/写入补齐。
        if let Ok(mut cache) = self.inner.cache.write() {
            cache.remove(session_id);
        }
        generation
    }

    fn begin_closing(&self, session_id: &SessionId) -> Option<u64> {
        self.inner.gate.begin_closing(session_id)
    }

    fn session_failed(&self, session_id: &SessionId) {
        if let Some(generation) = self.inner.gate.begin_closing(session_id) {
            self.inner.gate.release(session_id, generation);
        }
    }

    fn finish_closing<'a>(
        &'a self,
        session_id: &'a SessionId,
        generation: u64,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.finish_closing_impl(session_id, generation).await;
        })
    }
}

impl SessionMetaApi for SessionMeta {
    fn set_session_meta<'a>(
        &'a self,
        params: SetSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        Box::pin(self.set(params))
    }

    fn get_session_meta<'a>(
        &'a self,
        session_id: &'a SessionId,
        plugin_name: &'a str,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Option<MetaValue>, MetaError>> {
        Box::pin(self.get(session_id, plugin_name, name))
    }

    fn get_session_metas<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<MetaSnapshot, MetaError>> {
        Box::pin(self.snapshot(session_id))
    }

    fn get_session_metas_cached_batch<'a>(
        &'a self,
        sessions: &'a [(SessionId, Revision)],
    ) -> BoxFuture<'a, Result<HashMap<SessionId, MetaSnapshot>, MetaError>> {
        Box::pin(self.cached_batch(sessions))
    }

    fn delete_session_meta_key<'a>(
        &'a self,
        params: DeleteSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        Box::pin(self.remove(params))
    }

    fn set_session_meta_detached<'a>(
        &'a self,
        params: SetSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        Box::pin(self.set_detached(params))
    }

    fn delete_session_meta_key_detached<'a>(
        &'a self,
        params: DeleteSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        Box::pin(self.remove_detached(params))
    }

    fn delete_session_meta<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), MetaError>> {
        Box::pin(self.delete(session_id))
    }
}

fn persist_error(name: &str, reason: String) -> MetaError {
    MetaError::Persist {
        name: name.to_string(),
        reason,
    }
}

fn transcript_error(name: &str, error: TranscriptError) -> MetaError {
    match error {
        TranscriptError::StaleRevision { expected, actual } => {
            MetaError::Stale { expected, actual }
        }
        error => persist_error(name, format!("append metadata event failed: {error:?}")),
    }
}

/// 把存储调用交给阻塞线程池；没有异步运行时（同步调用方）时直接在当前线程执行。
async fn run_blocking_positional<T, F>(work: F) -> Result<T, String>
where
    F: FnOnce() -> Result<T, String> + Send + 'static,
    T: Send + 'static,
{
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => match handle.spawn_blocking(work).await {
            Ok(result) => result,
            Err(error) => Err(format!("session_meta blocking task failed: {error}")),
        },
        Err(_) => work(),
    }
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}
