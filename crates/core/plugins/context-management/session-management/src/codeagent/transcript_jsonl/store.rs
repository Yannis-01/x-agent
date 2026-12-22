//! transcript-jsonl 的后端装配：[`JsonlStore`] 把路径布局、单写者写队列、链逻辑、加载缓存与
//! 摘要扫描接到 [`TranscriptStoreBackend`] 的 8 个方法之后，并提供配置指纹
//! （[`TranscriptStoreBackend::config_fingerprint`]，供契约层裁决同类后端的幂等重注册）。
//!
//! `cd` 切换工作目录时的转录迁移在 [`relocate`] 模块：先 flush，再原子性尽量地搬主文件与会话目录，
//! 成功后替换登记项，使后续读写落到新项目目录。
//!
//! # 状态布局
//! - `sessions`：本进程已登记的会话——持久化启用时由 `create_transcripts` 创建（未登记且推导路径上没有文件时，先在
//!   全部项目目录里找同 ID 的既有转录，找到就沿用它的路径，R36），或 `append` / `flush` / `read` 时从
//!   盘上**采纳**既有文件（采纳 = 修复末尾半行 + 登记；关闭持久化时只读侧可以登记）→
//!   [`SessionState`]。**会话的全部路径都从这里派生**
//!   （主文件 `file`、会话目录 `dir`、子代理文件 `dir/subagents/agent-{id}.jsonl`），保证写队列、栅栏与
//!   删除用的是同一个 `PathBuf`（写队列按路径取键，Windows 下大小写与拼写必须一致）。
//! - 每个写入目标（主链 / 每个子代理）一个 [`ChainRuntime`]：**一把锁同时保护修订计数与链状态**。
//!   首次访问时在锁外经 `LoadCache` 读盘，再锁内重建 `revision = 记录条数` 与 `ChainState`；
//!   子代理文件没有 `create_transcripts`，首次写入前同样先修复末尾半行。
//! - `path_cache`：全局扫描的正面结果缓存（brief 规定的读路径查找层级；与 `sessions` 同步写入 / 移除）。
//! - `deleted`：删除栅栏，只增不减（不可逆终态）。创建、读 / 写两条定位、采纳登记与入队前的同步段
//!   各查一次：已删会话既不能被重建，也不能被扫描到的旧文件"采纳"回来；子代理转录的读取（不带显式
//!   路径）同样被拦。入队前同步段的复查命中时，本次调用刚建出来的子代理文件一并移除，不留幽灵。
//! - `receipts`：`(session_id, operation_id) → 回执` 的进程内幂等表（JSONL 行没有 operation_id，
//!   跨重启幂等仅 SQLite 成立）。
//! - 记录本身不缓存在这里：统一经 `LoadCache` 读取，每次成功写入后失效对应文件。
//!
//! # 校验顺序与 persistence 开关
//! 会话 ID 在任何 `find_*` 扫描之前校验；子代理 ID 在定位 / 采纳 / 修复之前校验——被拒的条目既不
//! 触碰磁盘，也不登记会话。`persistence_enabled == false` 时 `create_transcripts` / `append_entry`
//! 返回 `BackendUnavailable`，不建文件或内存状态；读路径仍可读取旧文件，删除维持原有语义。
//!
//! # 末尾半行
//! 崩溃可能留下没有 `\n` 结尾的半行。`repair::create_transcript_file`（create 与全部采纳路径共用，子代理文件
//! 在首次写入前也走它）把文件截断到最后一个 `\n`：否则下一次追加的新行会接在半行后面、整行不可解析。
//!
//! # 并发模型
//! - 全部 `std::sync` 锁只在同步代码段内短暂持有，**绝不跨越 `.await`**。
//! - 追加的同步段（修订校验 → 链字段赋值 → 占号 → 入队）在同一把 `ChainRuntime` 锁内完成、
//!   无 await；写回执的等待在锁外。
//! - 末尾半行的修复（一次截断）与写队列的追加由写引擎的单写者锁串行：再次 `create_transcripts`
//!   修复**已登记**会话的文件之前先 `wait_active_drain().await`（在任何 std 锁之前）；首次创建 / 采纳
//!   时该文件在本进程里还没有任何入队，不必等。
//! - 迁移与写入路径共用会话级迁移锁 `relocate_locks`（`tokio::sync::RwLock`，与 `operation_locks`
//!   一样是可跨 `.await` 持有的异步锁）：追加 / `create_transcripts` / `flush` 持读锁覆盖各自
//!   "解析写入目标 → 入队或落盘"的段落，`relocate_transcript` 持写锁覆盖整个搬运动作
//!   （互斥原因与锁序见 [`relocate`] 模块文档）。
//! - 嵌套顺序只有 `runtime → engine.queues`（入队时）、`sessions → path_cache`，以及 `relocate` 锁在
//!   它们之外（先取 `relocate` 锁，再取 std 锁）；写引擎、`LoadCache` 与 `relocate` 锁的持有者从不
//!   反向获取本模块的锁，不会死锁。
//!
//! # 回执确定性
//! `entry_seq == revision`；`receipt_id = "{session_id}:{revision}"`。修订 = 下一条待分配的
//! 修订号：首次访问由盘上记录数重建，每条成功入队 `+1`；`expected_revision` 与之不等 →
//! `StaleRevision`。写失败不回退游标（设计允许修订空洞，读侧对悬空父节点回退处理）。
//!
//! 必须在 tokio 运行时内使用（写队列武装定时器；文件 IO 在 `spawn_blocking` 上）。

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::task::{Context, Poll};
use std::time::Duration;

use context_management_contracts::BoxFuture;
use context_management_contracts::transcript::JSONL_BACKEND_KIND;
use context_management_contracts::transcript::transcript::{
    AgentId, AppendReceipt, BoxEntryStream, DeleteReport, EntryRecord, EntryType, EntryValue,
    OperationId, ReadChunk, ReadDirection, ReadParams, ReadRange, ReadStreamParams, Revision,
    SubSessionSummary, TranscriptError, TranscriptForkReport, TranscriptForkRequest,
    TranscriptStoreBackend, TranscriptStoreEnvironment, TranscriptSummary, TranscriptTarget,
};
use context_management_contracts::transcript::{empty_entry_stream, error_entry_stream};
use core_contracts::SessionId;
use futures_util::StreamExt;

use super::format::{
    FORMAT_VERSION, INTERNAL_REVISION, LEGACY_INTERNAL_REVISION, RecordKind, entry_message_count,
    entry_type, record_kind,
};
use super::identity::IdentityState;
use super::layout::{
    Layout, SUBAGENTS_DIR, TRANSCRIPT_SUFFIX, validate_agent_id, validate_session_id,
};
use super::lite;
use super::load::{LoadCache, LoadedTranscript};
use super::uuid_bloom::UuidBloom;
use super::write_engine::{FLUSH_INTERVAL, MAX_CHUNK_BYTES, WriteEngine};
use super::write_init::{WriteInit, WriteStamp};

const LOG_TARGET: &str = "codeagent_transcript_jsonl";

mod append;
mod branch;
mod branch_stream;
mod config;
mod delete;
mod fork;
mod path;
mod relocate;
mod repair;
mod shared;
pub use config::JsonlStoreConfig;
use delete::DeletePlan;
use repair::ensure_transcript_file;
pub use shared::SharedJsonlStore;

// ---- 运行时状态 ----

/// 一个写入目标（主链或某个子代理）的运行时：修订计数与已落盘 uuid 由同一把锁保护。
#[derive(Default)]
struct ChainRuntime {
    /// 下一条待分配的修订号（= 已占号条数；首次访问时由盘上记录数重建）。
    revision: Revision,
    /// 已占号记录的累积消息数（写入端每条记录带上截至本条的累积值）。
    message_count: u64,
    identity: IdentityState,
    /// 历史 uuid Bloom 预筛；`bloom_loaded` 为真时可排除不存在的 uuid。
    bloom: UuidBloom,
    bloom_loaded: bool,
    /// 追加时是否必须保留 Runtime v2 的 `_codeagentRevision` 键。
    legacy_revision_key: bool,
    /// 是否已从盘上重建过。
    initialized: bool,
    /// 文件还没有任何条目：下一条写出的条目要带上格式版本。
    format_pending: bool,
}

impl ChainRuntime {
    /// 首次访问时用 [`WriteInit`] 重建修订与链状态；已初始化则不动。
    /// 文件第一条条目没有当前格式版本时返回 `false`（拒绝升级旧格式）。
    fn initialize(&mut self, init: WriteInit) -> bool {
        if self.initialized {
            return true;
        }
        if init.has_records && init.format != Some(FORMAT_VERSION) {
            return false;
        }
        // 空文件（含刚创建、尚无条目的文件）由本次写入补格式版本。
        self.format_pending = !init.has_records;
        self.legacy_revision_key = init.legacy_revision_key;
        self.revision = init.revision;
        self.message_count = init.message_count;
        // branch 形态的目标文件自身只有头部指针：写入侧从父会话的基线边界续号，父子修订不重复。
        if let Some(branch) = init.branch {
            self.revision = self.revision.max(branch.parent_revision);
        }
        self.identity = init.identity;
        self.bloom = init.bloom;
        self.bloom_loaded = init.bloom_loaded;
        self.initialized = true;
        true
    }
}

fn is_initialized(runtime: &Mutex<ChainRuntime>) -> bool {
    runtime.lock().unwrap().initialized
}

fn bloom_loaded(runtime: &Mutex<ChainRuntime>) -> bool {
    runtime.lock().unwrap().bloom_loaded
}

/// 显式 uuid 追加前补建历史 Bloom 预筛（不加载完整去重索引）。
fn merge_loaded_bloom(runtime: &Mutex<ChainRuntime>, loaded: UuidBloom) {
    let mut rt = runtime.lock().unwrap();
    rt.bloom = loaded;
    rt.bloom_loaded = true;
}

fn initialize(runtime: &Mutex<ChainRuntime>, init: WriteInit) -> bool {
    runtime.lock().unwrap().initialize(init)
}

/// 写失败后的回滚：撤销 `recorded` 里的 uuid（游标不回退）；失败条目声明过格式版本时，
/// 让下一条条目重新声明——这条条目没有完整落盘，文件仍然缺格式版本。
fn rollback_failed_append(
    runtime: &Mutex<ChainRuntime>,
    uuid: Option<&str>,
    declared_format: bool,
    message_count_delta: u64,
) {
    let mut runtime = runtime.lock().unwrap();
    runtime.message_count = runtime.message_count.saturating_sub(message_count_delta);
    if let Some(uuid) = uuid {
        runtime.identity.remove(uuid);
    }
    if declared_format {
        runtime.format_pending = true;
    }
}

/// 子代理转录的写入目标。
struct AgentState {
    file: PathBuf,
    runtime: Mutex<ChainRuntime>,
}

/// 会话在本进程内的登记项；会话的全部路径都从这里派生。
struct SessionState {
    /// 会话主转录 `{project_dir}/{sid}.jsonl`。
    file: PathBuf,
    /// 会话目录 `{project_dir}/{sid}/`（主文件不在它之下）。
    dir: PathBuf,
    main: Mutex<ChainRuntime>,
    sidechains: Mutex<HashMap<AgentId, Arc<AgentState>>>,
}

impl SessionState {
    fn new(file: PathBuf, dir: PathBuf) -> Self {
        Self {
            file,
            dir,
            main: Mutex::new(ChainRuntime::default()),
            sidechains: Mutex::new(HashMap::new()),
        }
    }

    /// 子代理转录文件：`{dir}/subagents/agent-{agent_id}.jsonl`（与 `Layout::agent_file` 等价，
    /// 对采纳的会话同样可用）。
    fn agent_file(dir: &Path, agent_id: &str) -> PathBuf {
        dir.join(SUBAGENTS_DIR)
            .join(format!("agent-{agent_id}{TRANSCRIPT_SUFFIX}"))
    }

    /// 取得（必要时创建）子代理 `agent_id` 的写入目标；调用方须先校验 `agent_id`。
    fn agent(&self, agent_id: &str) -> Arc<AgentState> {
        let mut sidechains = self.sidechains.lock().unwrap();
        Arc::clone(sidechains.entry(agent_id.to_owned()).or_insert_with(|| {
            Arc::new(AgentState {
                file: Self::agent_file(&self.dir, agent_id),
                runtime: Mutex::new(ChainRuntime::default()),
            })
        }))
    }
}

/// 一次追加的写入目标。
enum Target {
    Main(Arc<SessionState>),
    Agent(Arc<AgentState>),
}

impl Target {
    fn file(&self) -> &Path {
        match self {
            Self::Main(state) => &state.file,
            Self::Agent(agent) => &agent.file,
        }
    }

    fn runtime(&self) -> &Mutex<ChainRuntime> {
        match self {
            Self::Main(state) => &state.main,
            Self::Agent(agent) => &agent.runtime,
        }
    }
}

/// JSONL 转录后端；实现 [`TranscriptStoreBackend`]。用 [`JsonlStore::new`] 构造。
/// 列表扫描缓存：记录文件身份、init 条目与尾部最大修订号，供读路径省掉重复打开。
#[derive(Clone)]
struct ScanCacheEntry {
    path: PathBuf,
    stamp: WriteStamp,
    init: Option<EntryRecord>,
    max_revision: Option<Revision>,
}

pub struct JsonlStore {
    cfg: JsonlStoreConfig,
    layout: Layout,
    engine: WriteEngine,
    /// 包在 `Arc` 里：fire-and-forget 删除的后台任务需要在 `'static` 任务中失效缓存。
    cache: Arc<LoadCache>,
    sessions: Mutex<HashMap<SessionId, Arc<SessionState>>>,
    deleted: RwLock<HashSet<SessionId>>,
    /// 按 config_home 共享：插件代次重启后仍能返回同一进程内的原回执。
    receipts: Arc<Mutex<HashMap<(SessionId, OperationId), AppendReceipt>>>,
    /// 同一 operation_id 的并发追加串行化：后来者等待首个结果，而不是重复入队。
    #[allow(clippy::type_complexity)]
    operation_locks: Mutex<HashMap<(SessionId, OperationId), Arc<tokio::sync::Mutex<()>>>>,
    /// 会话级迁移锁：写入路径（追加 / 创建 / flush）持读锁，`relocate_transcript` 持写锁，
    /// 使"解析写入目标 → 入队或落盘"与"搬运文件 → 换登记项"严格互斥。表项随本 store 存活
    /// （每个会话一项，与 `operation_locks` 同）。
    relocate_locks: Mutex<HashMap<SessionId, Arc<tokio::sync::RwLock<()>>>>,
    /// 显式 uuid 的并发追加串行化：首个写入完成前，重复 uuid 不提前返回成功。
    uuid_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// 主文件已删但目录清理失败的删除目标：保留到目录清理成功，供重试。
    pending_deletions: Arc<Mutex<HashMap<SessionId, DeletePlan>>>,
    path_cache: Mutex<HashMap<SessionId, PathBuf>>,
    /// 最近一次列表扫描得到的每会话头尾事实；只按文件身份（大小/mtime）命中。
    scan_cache: Mutex<HashMap<SessionId, ScanCacheEntry>>,
    /// 最近一次完整正向读算出的写侧初始化状态（单槽）：打开会话后紧接着的首次追加
    /// （例如恢复时的元数据事实写入）直接复用，不必再扫一遍整份转录。
    write_init: Mutex<Option<(PathBuf, WriteStamp, WriteInit)>>,
}

/// 流式冷启动读完整转录时顺带记录写侧初始化摘要：紧随其后的首次元数据写入无需再全量扫描文件。
fn wrap_write_init_summary(
    store: Arc<JsonlStore>,
    path: PathBuf,
    stamp: WriteStamp,
    format: Option<u64>,
    inner: BoxEntryStream<'static>,
) -> BoxEntryStream<'static> {
    struct SummaryStream {
        inner: BoxEntryStream<'static>,
        store: Arc<JsonlStore>,
        path: PathBuf,
        stamp: WriteStamp,
        format: Option<u64>,
        legacy_revision_key: bool,
        max_revision: Option<Revision>,
        message_count: u64,
        has_records: bool,
        bloom: UuidBloom,
        failed: bool,
        done: bool,
    }
    impl futures_util::Stream for SummaryStream {
        type Item = Result<Vec<EntryRecord>, TranscriptError>;
        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            let this = self.as_mut().get_mut();
            match Pin::new(&mut this.inner).poll_next(cx) {
                Poll::Ready(Some(Ok(batch))) => {
                    if !batch.is_empty() {
                        this.has_records = true;
                        this.message_count =
                            batch.iter().fold(this.message_count, |total, record| {
                                total.saturating_add(entry_message_count(&record.entry))
                            });
                        let max = this.max_revision.unwrap_or(0);
                        this.max_revision = Some(
                            batch
                                .iter()
                                .map(|record| record.revision)
                                .fold(max, Revision::max),
                        );
                        for record in &batch {
                            this.legacy_revision_key |= record
                                .entry
                                .get(LEGACY_INTERNAL_REVISION)
                                .is_some_and(|_| record.entry.get(INTERNAL_REVISION).is_none());
                            this.bloom.add_entry(&record.entry);
                        }
                    }
                    Poll::Ready(Some(Ok(batch)))
                }
                Poll::Ready(Some(Err(error))) => {
                    this.failed = true;
                    Poll::Ready(Some(Err(error)))
                }
                Poll::Ready(None) => {
                    if !this.done {
                        this.done = true;
                        if !this.failed {
                            let init = WriteInit {
                                format: this.format,
                                legacy_revision_key: this.legacy_revision_key,
                                branch: None,
                                read_failed: false,
                                has_records: this.has_records,
                                revision: this
                                    .max_revision
                                    .map_or(0, |revision| revision.saturating_add(1)),
                                message_count: this.message_count,
                                identity: super::identity::IdentityState::default(),
                                identity_loaded: false,
                                bloom: std::mem::take(&mut this.bloom),
                                bloom_loaded: true,
                            };
                            this.store
                                .remember_write_init(this.path.clone(), this.stamp, init);
                        }
                    }
                    Poll::Ready(None)
                }
                Poll::Pending => Poll::Pending,
            }
        }
    }
    let file_len = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
    Box::pin(SummaryStream {
        inner,
        store,
        path,
        stamp,
        format,
        legacy_revision_key: false,
        max_revision: None,
        message_count: 0,
        has_records: false,
        bloom: UuidBloom::for_file_len(file_len),
        failed: false,
        done: false,
    })
}

impl JsonlStore {
    /// 用给定配置构造后端；只做路径运算，不触碰磁盘。
    pub fn new(cfg: JsonlStoreConfig) -> Self {
        let layout = Layout::new(&cfg.config_home);
        let engine = WriteEngine::new(FLUSH_INTERVAL, MAX_CHUNK_BYTES);
        let receipts = shared_receipts(&cfg.config_home);
        Self {
            cfg,
            layout,
            engine,
            cache: Arc::default(),
            sessions: Mutex::new(HashMap::new()),
            deleted: RwLock::new(HashSet::new()),
            receipts,
            operation_locks: Mutex::new(HashMap::new()),
            relocate_locks: Mutex::new(HashMap::new()),
            uuid_locks: Mutex::new(HashMap::new()),
            pending_deletions: Arc::default(),
            path_cache: Mutex::new(HashMap::new()),
            scan_cache: Mutex::new(HashMap::new()),
            write_init: Mutex::new(None),
        }
    }

    /// 列表扫描缓存里仍然有效的尾部修订号；逐个校验文件身份，变化的会话不返回。
    pub(crate) async fn cached_max_revisions(
        &self,
        session_ids: &[SessionId],
    ) -> Vec<(SessionId, Revision)> {
        let entries: Vec<(SessionId, PathBuf, WriteStamp, Revision)> = match self.scan_cache.lock()
        {
            Ok(cache) => session_ids
                .iter()
                .filter_map(|session_id| {
                    let entry = cache.get(session_id)?;
                    let revision = entry.max_revision?;
                    Some((
                        session_id.clone(),
                        entry.path.clone(),
                        entry.stamp,
                        revision,
                    ))
                })
                .collect(),
            Err(_) => return Vec::new(),
        };
        tokio::task::spawn_blocking(move || {
            entries
                .into_iter()
                .filter(|(_, path, stamp, _)| stamp.matches(path))
                .map(|(session_id, _, _, revision)| (session_id, revision))
                .collect()
        })
        .await
        .unwrap_or_default()
    }

    /// 写引擎句柄：插件卸载时可先撤销注册、再排空已入队的写入。
    pub(crate) fn write_engine(&self) -> WriteEngine {
        self.engine.clone()
    }

    /// 测试专用写队列构造入口；参数不会写入产品配置或配置指纹。
    #[doc(hidden)]
    pub fn with_test_write_settings(
        cfg: JsonlStoreConfig,
        flush_interval: Duration,
        max_chunk_bytes: usize,
    ) -> Self {
        let mut store = Self::new(cfg);
        store.engine = WriteEngine::new(flush_interval, max_chunk_bytes);
        store
    }

    /// 会话是否已被删除栅栏拦截。
    fn is_deleted(&self, session_id: &SessionId) -> bool {
        self.deleted.read().unwrap().contains(session_id)
    }

    /// 已登记会话的 `SessionState`。
    fn registered(&self, session_id: &SessionId) -> Option<Arc<SessionState>> {
        self.sessions.lock().unwrap().get(session_id).cloned()
    }

    /// 会话级迁移锁：迁移持写锁，写入路径持读锁。锁表被毒化时照常复用表内条目（与
    /// `receipts` 一致）：迁移互斥不能因一次 panic 静默失效。
    fn relocation_lock(&self, session_id: &SessionId) -> Arc<tokio::sync::RwLock<()>> {
        let mut locks = self
            .relocate_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(
            locks
                .entry(session_id.clone())
                .or_insert_with(|| Arc::new(tokio::sync::RwLock::new(()))),
        )
    }

    /// `(session_id, operation_id)` 已记录的回执。
    fn lookup_receipt(&self, session_id: &SessionId, operation_id: &str) -> Option<AppendReceipt> {
        self.receipts
            .lock()
            .unwrap()
            .get(&(session_id.clone(), operation_id.to_owned()))
            .cloned()
    }

    /// 写路径 / flush 的会话定位：已删 → `DeleteFenced`；登记项 → 全局扫描到既有文件则采纳
    /// （`repair` 时修复末尾半行 + 登记）→ 都没有则 `BackendUnavailable`。采纳时的修复失败同样返回
    /// `Err(IoError)`：半行未修复就追加，新行会接在半行后面整行不可解析。
    /// `flush` 在 `persistence_enabled == false` 时传 `repair = false`：不写盘、不建文件。
    async fn locate_session_for_write(
        &self,
        session_id: &SessionId,
        repair: bool,
    ) -> Result<Arc<SessionState>, TranscriptError> {
        if self.is_deleted(session_id) {
            return Err(delete_fenced(session_id));
        }
        if let Some(state) = self.registered(session_id) {
            return Ok(state);
        }
        let file = self
            .layout
            .find_session_file(session_id.as_str())
            // 子代理形态的会话主转录没有 `{sid}.jsonl`：按会话目录下的子代理文件反查。
            .or_else(|| self.layout.find_session_agent_file(session_id.as_str()))
            .ok_or_else(|| unavailable(session_id))?;
        adopt_found_session(self, session_id, file, repair).await
    }

    /// 只读定位会话的既有转录：登记项 → 正面结果缓存 → 全局扫描同 ID 的既有文件（主转录或
    /// 子代理形态）。不采纳、不修复、不建文件：`Unregistered` 表示文件只在盘上、尚未登记，由调用方
    /// 决定是否采纳。已删除的会话由调用方先行处理。
    fn locate_existing_transcript(&self, session_id: &SessionId) -> Option<ExistingTranscript> {
        if let Some(state) = self.registered(session_id) {
            return Some(ExistingTranscript::Known(state.file.clone()));
        }
        if let Some(cached) = self.path_cache.lock().unwrap().get(session_id).cloned() {
            return Some(ExistingTranscript::Known(cached));
        }
        self.layout
            .find_session_file(session_id.as_str())
            .or_else(|| self.layout.find_session_agent_file(session_id.as_str()))
            .map(ExistingTranscript::Unregistered)
    }

    /// 读路径的会话定位：已删 → `None`；登记项或缓存里的落点直接返回；全局扫描到尚未登记的既有
    /// 文件则采纳（`persistence_enabled` 时修复末尾半行，否则只登记）。采纳时的修复失败只告警：
    /// 照常只读该文件、不登记，留给之后的 append / flush 重试；采纳期间被删除则按已删除处理
    /// （`None`）。文件不存在时返回登记项的路径，由加载器按空结果处理。
    async fn locate_session_for_read(&self, session_id: &SessionId) -> Option<PathBuf> {
        if self.is_deleted(session_id) {
            return None;
        }
        match self.locate_existing_transcript(session_id)? {
            ExistingTranscript::Known(file) => Some(file),
            ExistingTranscript::Unregistered(file) => {
                match adopt_found_session(
                    self,
                    session_id,
                    file.clone(),
                    self.cfg.persistence_enabled,
                )
                .await
                {
                    Ok(state) => Some(state.file.clone()),
                    Err(TranscriptError::DeleteFenced { .. }) => None,
                    Err(error) => {
                        agent_telemetry::event!(
                            Warn,
                            "repairing adopted transcript failed; reading it without registering",
                        );
                        tracing::warn!(
                            target: LOG_TARGET,
                            path = %file.display(),
                            ?error,
                            "repairing adopted transcript failed; reading it without registering"
                        );
                        Some(file)
                    }
                }
            }
        }
    }

    /// 子代理转录的定位：显式路径 → 登记项的会话目录 → 全局扫描。
    fn locate_agent_file(
        &self,
        session_id: &SessionId,
        agent_id: &str,
        explicit_path: Option<&Path>,
    ) -> Option<PathBuf> {
        if let Some(path) = explicit_path {
            return Some(path.to_path_buf());
        }
        match self.registered(session_id) {
            Some(state) => Some(SessionState::agent_file(&state.dir, agent_id)),
            None => self.layout.find_agent_file(session_id.as_str(), agent_id),
        }
    }

    /// 子代理会话的读路径定位：只认 `{父会话目录}/subagents/agent-{session_id}.jsonl`。
    ///
    /// 与 [`Self::locate_session_for_read`] 的区别是**不回落全局扫描**：调用方要的是「这条会话确实挂
    /// 在那个父会话目录下」，扫到别的会话目录里的同名文件反而会把问题掩盖掉。父会话目录取自登记项，
    /// 否则全局扫描它的转录文件（会话目录恒为 `{project_dir}/{session_id}`，见 [`session_dir_of`]）。
    ///
    /// 已登记 / 已缓存时同样要校验断言的父会话：登记项回答的是「这条会话的转录在哪」，不是「它挂在
    /// 哪个父会话下」。不校验就会在命中内存时把传错的父会话静默放过（查询侧靠摘要比对兜住，打开
    /// 侧没有第二道检查）。
    async fn locate_sub_session_for_read(
        &self,
        session_id: &SessionId,
        parent_session_id: &SessionId,
    ) -> Option<PathBuf> {
        if self.is_deleted(session_id) {
            return None;
        }
        let known = self
            .registered(session_id)
            .map(|state| state.file.clone())
            .or_else(|| self.path_cache.lock().unwrap().get(session_id).cloned());
        if let Some(file) = known {
            return (sub_session_parent(&file, session_id) == Some(parent_session_id.as_str()))
                .then_some(file);
        }
        let parent_file = self.layout.find_session_file(parent_session_id.as_str())?;
        let parent_dir = session_dir_of(&parent_file, parent_session_id);
        let file = SessionState::agent_file(&parent_dir, session_id.as_str());
        if !file.is_file() {
            return None;
        }
        match adopt_found_session(self, session_id, file.clone(), self.cfg.persistence_enabled)
            .await
        {
            Ok(state) => Some(state.file.clone()),
            Err(TranscriptError::DeleteFenced { .. }) => None,
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "repairing adopted sub session transcript failed; reading it without registering",
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    path = %file.display(),
                    ?error,
                    "repairing adopted sub session transcript failed; reading it without registering"
                );
                Some(file)
            }
        }
    }

    /// 未登记会话的转录位置（R36）。
    ///
    /// 落点由 `parent_session_id` 决定：`None` 推导成 `{projects}/{sanitize(cwd)}/{sid}.jsonl`，
    /// `Some(parent)` 推导成父会话目录的 `subagents/agent-{sid}.jsonl`。推导路径上已有文件就沿用它；
    /// 没有则在全部项目目录里找同 ID 的既有转录——同一个 cwd 的另一种拼写（Windows 短路径、
    /// worktree 路径）会净化成另一个项目目录，不复用就会得到一份空转录、把历史劈成两份；都没有
    /// 才返回推导路径（调用方在那里新建）。会话目录恒为 `{project_dir}/{sid}`，因此子代理文件
    /// 始终落在该会话自己的目录下。
    fn locate_or_derive(
        &self,
        session_id: &SessionId,
        working_directory: &Path,
        parent_session_id: Option<&SessionId>,
    ) -> (PathBuf, PathBuf) {
        let derived = match parent_session_id {
            None => self
                .layout
                .session_file(working_directory, session_id.as_str()),
            Some(parent) => self.agent_session_file(session_id, parent, working_directory),
        };
        let dir = session_dir_of(&derived, session_id);
        if derived.is_file() {
            return (derived, dir);
        }
        // 既有转录可能来自另一种形态（旧数据、或同一会话换了落点）——先复用，不新建。
        if let Some(found) = self
            .layout
            .find_session_file(session_id.as_str())
            .or_else(|| self.layout.find_session_agent_file(session_id.as_str()))
        {
            let dir = session_dir_of(&found, session_id);
            return (found, dir);
        }
        (derived, dir)
    }

    /// 子代理会话的推导路径：父会话所在项目目录下的
    /// `{parent_session_id}/subagents/agent-{session_id}.jsonl`。
    ///
    /// 项目目录取父会话既有转录所在的目录（子代理只能由已存在的会话派生）；父会话定位不到时退回
    /// 本次工作目录推导的项目目录，并记一条 WARN——此时文件可能落到另一个项目目录。
    fn agent_session_file(
        &self,
        session_id: &SessionId,
        parent_session_id: &SessionId,
        working_directory: &Path,
    ) -> PathBuf {
        let project_dir = match self.layout.find_session_file(parent_session_id.as_str()) {
            Some(parent_file) => parent_file
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| self.layout.project_dir(working_directory)),
            None => {
                agent_telemetry::event!(
                    Warn,
                    "parent transcript not found; deriving the subagent transcript from the working directory",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    parent_session_id = parent_session_id.as_str(),
                    "parent transcript not found; deriving the subagent transcript from the working directory"
                );
                self.layout.project_dir(working_directory)
            }
        };
        project_dir
            .join(parent_session_id.as_str())
            .join(SUBAGENTS_DIR)
            .join(format!("agent-{}{TRANSCRIPT_SUFFIX}", session_id.as_str()))
    }

    /// `flush` 的主体：**不取**迁移锁，供已经持写锁的迁移直接复用（读锁重入会自锁）。
    /// 先主文件、再逐个已登记的子代理文件；全部尝试后返回首个写入错误，不让一个文件的故障掩盖
    /// 其他文件仍未落盘。
    async fn flush_queues(&self, session_id: &SessionId) -> Result<(), TranscriptError> {
        let state = self
            .locate_session_for_write(session_id, self.cfg.persistence_enabled)
            .await?;
        let mut files = vec![state.file.clone()];
        files.extend(
            state
                .sidechains
                .lock()
                .unwrap()
                .values()
                .map(|agent| agent.file.clone()),
        );
        let mut first_error = None;
        for file in &files {
            if let Err(reason) = self.engine.flush_path(file).await {
                first_error.get_or_insert(reason);
            }
        }
        first_error.map_or(Ok(()), |reason| Err(io_error(session_id, reason)))
    }

    /// 会话关闭或删除：尽力排空该会话写队列后，释放进程内的会话登记、路径缓存、
    /// 迁移/操作锁槽位与读取缓存。
    ///
    /// 跨代次幂等回执（`receipts`）与删除栅栏（`deleted`）属于持久幂等/墓碑语义，保留不删。
    pub(crate) async fn forget_session(&self, session_id: &SessionId) {
        let _ = self.flush_queues(session_id).await;
        let mut paths: Vec<PathBuf> = Vec::new();
        let state = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_id);
        if let Some(state) = state {
            paths.push(state.file.clone());
            let sidechains = state
                .sidechains
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            paths.extend(sidechains.values().map(|agent| agent.file.clone()));
        }
        if let Some(path) = self
            .path_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_id)
        {
            paths.push(path);
        }
        self.relocate_locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_id);
        self.operation_locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|(sid, _), _| sid != session_id);
        for path in &paths {
            self.cache.invalidate(path);
        }
    }

    /// 记住一次完整读得到的写侧初始化状态（单槽，带文件身份快照）。
    fn remember_write_init(&self, path: PathBuf, stamp: WriteStamp, init: WriteInit) {
        if let Ok(mut slot) = self.write_init.lock() {
            *slot = Some((path, stamp, init));
        }
    }

    /// 取出与当前文件状态匹配的写侧初始化状态；过期则丢弃。
    fn take_write_init(&self, path: &Path) -> Option<WriteInit> {
        let mut slot = self.write_init.lock().ok()?;
        let matches = slot
            .as_ref()
            .is_some_and(|(stored, stamp, _)| stored == path && stamp.matches(path));
        if matches {
            return slot.take().map(|(_, _, init)| init);
        }
        if slot.as_ref().is_some_and(|(stored, _, _)| stored == path) {
            *slot = None;
        }
        None
    }
}

type ReceiptTable = Arc<Mutex<HashMap<(SessionId, OperationId), AppendReceipt>>>;

static RECEIPT_TABLES: OnceLock<Mutex<HashMap<PathBuf, ReceiptTable>>> = OnceLock::new();

fn shared_receipts(config_home: &Path) -> ReceiptTable {
    let mut tables = RECEIPT_TABLES
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Arc::clone(
        tables
            .entry(config_home.to_path_buf())
            .or_insert_with(|| Arc::new(Mutex::new(HashMap::new()))),
    )
}

impl TranscriptStoreBackend for JsonlStore {
    fn kind(&self) -> &'static str {
        JSONL_BACKEND_KIND
    }

    fn translation_store_environment(&self) -> Option<TranscriptStoreEnvironment> {
        Some(TranscriptStoreEnvironment {
            config_home: self.cfg.config_home.clone(),
            session_data_dir: self.layout.projects_root().to_path_buf(),
        })
    }

    /// 以目标会话身份派生新转录：clone / branch 的落盘语义只在这里实现一次。
    fn fork_transcript(
        &self,
        request: TranscriptForkRequest,
    ) -> BoxFuture<'_, Result<TranscriptForkReport, TranscriptError>> {
        Box::pin(self.fork_transcript_inner(request))
    }

    /// 列出所有带转录的会话 ID（含子代理形态存放的会话）。
    fn list_session_ids(&self) -> BoxFuture<'_, Result<Vec<SessionId>, TranscriptError>> {
        Box::pin(async move {
            Ok(self
                .layout
                .list_session_ids()
                .into_iter()
                .map(SessionId::new)
                .collect())
        })
    }

    /// 配置指纹 = 配置的 JSON 序列化，恒为 `Some`（仅包含有效的产品配置）。
    /// 序列化不会失败；万一失败退化为空串，而不是 `None`（`None` 会让同类重注册一律冲突）。
    fn config_fingerprint(&self) -> Option<String> {
        Some(serde_json::to_string(&self.cfg).unwrap_or_default())
    }

    fn create_transcripts<'a>(
        &'a self,
        session_id: &'a SessionId,
        working_directory: &'a Path,
        parent_session_id: Option<SessionId>,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        Box::pin(async move {
            validate_session_id(session_id)?;
            if let Some(parent) = parent_session_id.as_ref() {
                validate_session_id(parent)?;
            }
            if !self.cfg.persistence_enabled {
                return Err(unavailable(session_id));
            }
            if self.is_deleted(session_id) {
                return Err(delete_fenced(session_id));
            }
            // 迁移锁读锁：覆盖"取登记项 / 推导路径 → 修复并登记"。否则迁移搬完文件后，这里仍可能
            // 按迁移前解析出的旧路径把（空）文件重建出来，而登记项已经指向新位置。
            let relocation = self.relocation_lock(session_id);
            let _relocation = relocation.read().await;
            // 已登记的会话沿用既有路径（修订计数与链状态保留）；否则由工作目录推导，推导路径上没有
            // 文件时先复用别的项目目录里同 ID 的既有转录（R36）。
            let registered = self.registered(session_id);
            let (file, dir) = match &registered {
                Some(state) => (state.file.clone(), state.dir.clone()),
                None => {
                    self.locate_or_derive(session_id, working_directory, parent_session_id.as_ref())
                }
            };
            // 已登记会话的文件可能正有写队列的批次在追加：修复末尾半行之前先等在途
            // drain 写完。首次创建 / 采纳时该文件在本进程里还没有任何入队。
            if registered.is_some() {
                self.engine.wait_active_drain().await;
            }
            ensure_transcript_file(file.clone())
                .await
                .map_err(|error| io_error(session_id, error))?;
            // 创建期间被并发删除：不登记，尽力移除刚建的文件，按栅栏拒绝。
            if self.is_deleted(session_id) {
                if let Err(error) = fs::remove_file(&file) {
                    log_cleanup_failure(session_id, &file, &error);
                }
                return Err(delete_fenced(session_id));
            }
            if registered.is_none() {
                let mut sessions = self.sessions.lock().unwrap();
                sessions
                    .entry(session_id.clone())
                    .or_insert_with(|| Arc::new(SessionState::new(file.clone(), dir.clone())));
            }
            self.path_cache
                .lock()
                .unwrap()
                .insert(session_id.clone(), file);
            Ok(())
        })
    }

    fn append_entry<'a>(
        &'a self,
        session_id: &'a SessionId,
        entry: EntryValue,
        expected_revision: Option<Revision>,
        operation_id: Option<OperationId>,
    ) -> BoxFuture<'a, Result<AppendReceipt, TranscriptError>> {
        Box::pin(self.append_entry_inner(session_id, entry, expected_revision, operation_id))
    }
    /// 按查询参数读取**原始条目**（语义见 trait 文档）：返回落盘顺序的记录，不做视图重放。
    ///
    /// - `skip_file_history_snapshots`：丢弃 `EntryType::FileHistorySnapshot` 条目，与 `select` /
    ///   `key_values` / `range` 一样发生在 `limit` 与方向截取**之前**；
    /// - `op`、压缩边界、回退边界原样返回，编辑历史的视图重放由会话层负责；
    /// - branch 形态的会话先把父会话基线拼在本会话记录之前（记录拼接，不是视图重放）。
    ///
    /// 目标文件不存在（从未落盘、persistence 关闭、子代理文件尚未写出）返回 `Ok([])`。
    fn read_events<'a>(
        &'a self,
        target: &'a TranscriptTarget,
        params: &'a ReadParams,
    ) -> BoxFuture<'a, Result<Vec<EntryRecord>, TranscriptError>> {
        Box::pin(async move {
            // `select` 与跳过快照下推到流式读取：被排除的现代行连 JSON 都不解析；
            // 其余过滤、limit 与方向仍在这里收齐后应用（结果恒按落盘顺序）。
            let mut records = self
                .read_all_events(target, stream_params_for(params))
                .await?;
            // branch 基线来自父会话，没经过流参数过滤，这里统一再过滤一次（幂等）。
            records.retain(|record| passes_filters(record, params));
            apply_limit_owned(&mut records, params);
            Ok(records)
        })
    }

    /// 流式读取（语义见 trait 文档）：定位到文件后在阻塞线程上按有界读缓冲逐行（正向）或逐块
    /// （反向）扫描，不整份载入、也不做视图重放。
    fn read_events_stream<'a>(
        self: Arc<Self>,
        target: &'a TranscriptTarget,
        params: ReadStreamParams,
        chunk: ReadChunk,
    ) -> BoxEntryStream<'a> {
        Box::pin(
            futures_util::stream::once(async move {
                let session_id = session_of(target).clone();
                match self.resolve_read_target(target).await {
                    // branch 形态需要拼接父会话记录，不属于单文件流式读取：返回一个错误项。
                    Ok(Some(path)) => {
                        let cacheable = params.select.is_none()
                            && params.key_values.is_none()
                            && params.range.from == 0
                            && params.range.to.is_none()
                            && params.range.limit.is_none()
                            && params.limit.is_none()
                            && matches!(params.direction, ReadDirection::Forward)
                            && !params.skip_file_history_snapshots;
                        let tracked = if cacheable {
                            match super::stream::probe_head(&path, &session_id) {
                                Ok(Some(head))
                                    if head.format == Some(super::format::FORMAT_VERSION)
                                        && head.branch.is_some() =>
                                {
                                    return self
                                        .branch_entry_stream(session_id, path, params, chunk)
                                        .await;
                                }
                                Ok(Some(head))
                                    if head.format == Some(super::format::FORMAT_VERSION)
                                        && !head.legacy =>
                                {
                                    WriteStamp::of(&path).map(|stamp| {
                                        let inner = super::stream::spawn(
                                            path.clone(),
                                            session_id.clone(),
                                            params.clone(),
                                            chunk,
                                            true,
                                        );
                                        wrap_write_init_summary(
                                            Arc::clone(&self),
                                            path.clone(),
                                            stamp,
                                            head.format,
                                            inner,
                                        )
                                            as BoxEntryStream<'static>
                                    })
                                }
                                Ok(_) => None,
                                Err(error) => return error_entry_stream(error),
                            }
                        } else {
                            None
                        };
                        match tracked {
                            Some(stream) => stream,
                            None => super::stream::spawn(path, session_id, params, chunk, true),
                        }
                    }
                    // 目标确实没有历史（从未落盘、子代理文件尚未写出）：空流。
                    Ok(None) => empty_entry_stream(),
                    Err(error) => error_entry_stream(error),
                }
            })
            .flatten(),
        )
    }

    /// 耐久性收口：排空该会话主文件与已登记子代理文件的写队列。未登记的会话按写路径定位（盘上既有
    /// 文件则采纳；`persistence_enabled == false` 时只登记、不修复、不建文件）。
    fn flush<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        Box::pin(async move {
            validate_session_id(session_id)?;
            // 迁移锁读锁：覆盖"解析会话位置 → 排空队列"。迁移的写锁因此不会插在两者之间把文件搬走，
            // 排空也不会落到已被换掉的旧路径上。
            let relocation = self.relocation_lock(session_id);
            let _relocation = relocation.read().await;
            self.flush_queues(session_id).await
        })
    }

    fn delete_transcript<'a>(
        &'a self,
        session_id: &'a SessionId,
        await_deletion: bool,
    ) -> BoxFuture<'a, Result<DeleteReport, TranscriptError>> {
        Box::pin(self.delete_inner(session_id, await_deletion))
    }

    /// `cd` 切换工作目录用的转录迁移：把会话主文件与子代理目录搬到新工作目录对应的项目目录。
    ///
    /// 语义见 trait 文档；实现细节（写锁 → flush → 等 drain → rename / copy+remove → 更新登记与路径
    /// 索引）与锁序见 `relocate` 模块文档。
    fn relocate_transcript<'a>(
        &'a self,
        session_id: &'a SessionId,
        to_working_directory: &'a Path,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        Box::pin(self.relocate_inner(session_id, to_working_directory))
    }

    fn list_transcripts(
        &self,
        limit: Option<u32>,
    ) -> BoxFuture<'_, Result<Vec<TranscriptSummary>, TranscriptError>> {
        Box::pin(async move {
            let scanned = lite::scan_summaries_with_details(&self.layout, limit).await?;
            if let Ok(mut cache) = self.path_cache.lock() {
                for item in &scanned {
                    cache.insert(item.summary.session_id.clone(), item.path.clone());
                }
            }
            if let Ok(mut cache) = self.scan_cache.lock() {
                if limit.is_none() {
                    cache.clear();
                }
                for item in &scanned {
                    let session_id = item.summary.session_id.clone();
                    if let Some(stamp) = item.stamp {
                        cache.insert(
                            session_id,
                            ScanCacheEntry {
                                path: item.path.clone(),
                                stamp,
                                init: item.init.clone(),
                                max_revision: item.max_revision,
                            },
                        );
                    } else {
                        cache.remove(&session_id);
                    }
                }
            }
            Ok(scanned.into_iter().map(|item| item.summary).collect())
        })
    }

    fn list_sub_transcripts(
        &self,
        limit: Option<u32>,
    ) -> BoxFuture<'_, Result<Vec<SubSessionSummary>, TranscriptError>> {
        Box::pin(lite::scan_sub_summaries(&self.layout, limit))
    }

    /// 只读定位会话主转录文件（语义见 trait 文档）：登记项 → 缓存 → 全局扫描 → 按工作目录推导。
    fn transcript_path<'a>(
        &'a self,
        session_id: &'a SessionId,
        working_directory: Option<&'a Path>,
        parent_session_id: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<Option<PathBuf>, TranscriptError>> {
        Box::pin(self.transcript_path_inner(session_id, working_directory, parent_session_id))
    }
}

impl JsonlStore {
    /// 尝试用列表扫描缓存直接回答读请求；不适用时返回 `None` 交给常规读路径。
    fn scan_cache_answer(
        &self,
        target: &TranscriptTarget,
        path: &Path,
        params: &ReadStreamParams,
    ) -> Option<Vec<EntryRecord>> {
        if !matches!(target, TranscriptTarget::Session(_)) {
            return None;
        }
        let session_id = session_of(target);
        if self.scan_cache_hit(session_id, path, params)? {
            Some(self.scan_cache_records(session_id, params))
        } else {
            None
        }
    }

    /// 列表扫描缓存是否可安全回答这次读：文件身份未变，且满足 init 快路径或区间已越过尾部。
    fn scan_cache_hit(
        &self,
        session_id: &SessionId,
        path: &Path,
        params: &ReadStreamParams,
    ) -> Option<bool> {
        let entry = {
            let cache = self.scan_cache.lock().ok()?;
            cache.get(session_id).cloned()?
        };
        if entry.path != path || !entry.stamp.matches(path) {
            return None;
        }
        let init_query = params
            .select
            .as_ref()
            .is_some_and(|types| types.len() == 1 && types.contains(&EntryType::SessionInit))
            && params.limit == Some(1)
            && params.range.from == 0
            && params.range.to.is_none()
            && params.range.limit.is_none()
            && params.key_values.is_none()
            && matches!(params.direction, ReadDirection::Forward);
        if init_query && entry.init.is_some() {
            return Some(true);
        }
        let past_tail = entry
            .max_revision
            .is_some_and(|max| params.range.from > max)
            && params.range.to.is_none()
            && params.range.limit.is_none()
            && params.limit.is_none()
            && params.key_values.is_none()
            && matches!(params.direction, ReadDirection::Forward);
        past_tail.then_some(true)
    }

    /// 返回缓存命中的读结果（调用前已确认 `scan_cache_hit` 为真）。
    fn scan_cache_records(
        &self,
        session_id: &SessionId,
        params: &ReadStreamParams,
    ) -> Vec<EntryRecord> {
        let init_query = params
            .select
            .as_ref()
            .is_some_and(|types| types.len() == 1 && types.contains(&EntryType::SessionInit));
        if !init_query {
            return Vec::new();
        }
        self.scan_cache
            .lock()
            .ok()
            .and_then(|cache| cache.get(session_id).and_then(|entry| entry.init.clone()))
            .into_iter()
            .collect()
    }

    /// 读取目标转录的原始条目：用流式接口 `Full` 读完自身文件（可按 `stream_params` 提前剔除
    /// 未选中的行），branch 形态再拼上父会话基线（基线不经流参数过滤，由调用方统一过滤）。
    ///
    /// 文件读取按 [`super::stream::READ_BUFFER_BYTES`] 分块进行，`Full` 只影响交付批次而不影响读缓冲。
    async fn read_all_events(
        &self,
        target: &TranscriptTarget,
        stream_params: ReadStreamParams,
    ) -> Result<Vec<EntryRecord>, TranscriptError> {
        let Some(path) = self.resolve_read_target(target).await? else {
            return Ok(Vec::new());
        };
        let session_id = session_of(target);
        if let Some(records) = self.scan_cache_answer(target, &path, &stream_params) {
            return Ok(records);
        }
        // 先探测文件头：格式版本与分支基线是文件级信息，不能被流参数过滤掉。
        let Some(head) = super::stream::probe_head(&path, session_id)? else {
            return Ok(Vec::new());
        };
        if head.format != Some(FORMAT_VERSION) {
            return Err(unsupported_format(session_id, head.format));
        }
        // 完整正向读（无 select / 过滤 / 区间 / limit / 快照跳过）之后多半会紧跟首次写入：
        // 先记下文件身份，读完后把写侧初始化状态缓存到单槽，供追加直接复用。
        let cache_write_init = !head.legacy
            && head.branch.is_none()
            && stream_params.select.is_none()
            && stream_params.key_values.is_none()
            && stream_params.range.from == 0
            && stream_params.range.to.is_none()
            && stream_params.range.limit.is_none()
            && stream_params.limit.is_none()
            && matches!(stream_params.direction, ReadDirection::Forward)
            && !stream_params.skip_file_history_snapshots;
        let write_stamp = cache_write_init.then(|| WriteStamp::of(&path)).flatten();
        let write_path = write_stamp.map(|_| path.clone());
        // branch 形态要拼父会话基线，收齐后还要统一过滤 / 截取，不能把 limit/区间提前到流上。
        let stream_params = if head.branch.is_some() {
            ReadStreamParams {
                limit: None,
                range: Default::default(),
                ..stream_params
            }
        } else {
            stream_params
        };
        // 非零起点的尾部读取走反向流：元数据投影从水位之后补 replay 时通常没有新记录，
        // 只读文件尾一个块即可判定，不必正向扫完整份大转录。
        let backward_tail = !head.legacy
            && head.branch.is_none()
            && stream_params.range.from > 0
            && stream_params.range.to.is_none()
            && stream_params.range.limit.is_none()
            && stream_params.limit.is_none()
            && stream_params.key_values.is_none()
            && matches!(stream_params.direction, ReadDirection::Forward);
        let stream_params = if backward_tail {
            ReadStreamParams {
                direction: ReadDirection::Backward,
                ..stream_params
            }
        } else {
            stream_params
        };
        let mut stream = super::stream::spawn(
            path,
            session_id.clone(),
            stream_params,
            ReadChunk::Full,
            false,
        );
        let mut records = Vec::new();
        while let Some(batch) = stream.next().await {
            records.extend(batch?);
        }
        if backward_tail {
            records.reverse();
        }
        if head.branch.is_some() {
            let loaded = LoadedTranscript {
                records,
                branch: head.branch,
                read_failed: false,
                format: Some(FORMAT_VERSION),
            };
            Ok(self.resolve_branch_baseline(session_id, &loaded).await)
        } else {
            if let (Some(stamp), Some(path)) = (write_stamp, write_path)
                && records
                    .iter()
                    .all(|record| record_kind(&record.entry) != Some(RecordKind::Branch))
            {
                self.remember_write_init(
                    path,
                    stamp,
                    super::write_init::from_records(&records, head.format),
                );
            }
            Ok(records)
        }
    }

    /// 按目标定位待读取的转录文件；`Ok(None)` 表示确实没有文件（从未落盘、已删除、子代理文件尚未写出）。
    async fn resolve_read_target(
        &self,
        target: &TranscriptTarget,
    ) -> Result<Option<PathBuf>, TranscriptError> {
        match target {
            TranscriptTarget::Session(session_id) => {
                validate_session_id(session_id)?;
                Ok(self.locate_session_for_read(session_id).await)
            }
            TranscriptTarget::SubSession {
                session_id,
                parent_session_id,
            } => {
                validate_session_id(session_id)?;
                validate_session_id(parent_session_id)?;
                // 不回落全局扫描：父会话目录下没有这个文件就报不可用，调用方据此判「不属于该父会话」。
                match self
                    .locate_sub_session_for_read(session_id, parent_session_id)
                    .await
                {
                    Some(file) => Ok(Some(file)),
                    None => Err(unavailable(session_id)),
                }
            }
            TranscriptTarget::Agent {
                session_id,
                agent_id,
                explicit_path,
            } => {
                validate_session_id(session_id)?;
                validate_agent_id(agent_id)?;
                // 已删除会话的子代理转录同样按已删除处理（与 Session 目标一致），且不再去扫描。
                // 显式路径是调用方点名的文件（跨会话恢复），不受会话栅栏约束。
                if explicit_path.is_none() && self.is_deleted(session_id) {
                    return Ok(None);
                }
                Ok(self.locate_agent_file(session_id, agent_id, explicit_path.as_deref()))
            }
        }
    }
}

// ---- 私有辅助 ----

/// 采纳一个未在本进程创建的会话：`repair` 时先修复既有文件的末尾半行
/// （失败则不登记，下次重试）；随后再查一次删除栅栏（镜像 `create_transcripts`：修复期间被并发删除
/// → 不登记、自己刚建的空文件尽力移除、`DeleteFenced`）；最后登记——并发采纳时先登记者胜出，
/// 后来者复用同一个状态。
async fn adopt_found_session(
    store: &JsonlStore,
    session_id: &SessionId,
    file: PathBuf,
    repair: bool,
) -> Result<Arc<SessionState>, TranscriptError> {
    let mut created = false;
    if repair {
        created = ensure_transcript_file(file.clone())
            .await
            .map_err(|error| io_error(session_id, error))?;
    }
    if store.is_deleted(session_id) {
        if created && let Err(error) = fs::remove_file(&file) {
            log_cleanup_failure(session_id, &file, &error);
        }
        return Err(delete_fenced(session_id));
    }
    let mut sessions = store.sessions.lock().unwrap();
    let state = Arc::clone(sessions.entry(session_id.clone()).or_insert_with(|| {
        Arc::new(SessionState::new(
            file.clone(),
            session_dir_of(&file, session_id),
        ))
    }));
    drop(sessions);
    store
        .path_cache
        .lock()
        .unwrap()
        .insert(session_id.clone(), state.file.clone());
    Ok(state)
}

/// 会话目录 = 主文件所在的项目目录 / `{sid}`（与 `Layout::session_dir` 等价，对采纳的会话同样成立）。
///
/// 子代理会话的主转录在 `{project_dir}/{parent_session_id}/subagents/agent-{sid}.jsonl`，旧形态在
/// `{session_id}/subagents/agent-*.jsonl`——两种形态的会话目录都是 `{project_dir}/{sid}`（它用来放
/// 该会话自己派生的子代理），因此统一回退两级取项目目录。
/// 只读定位到的既有转录：`Known` 是登记项或正面结果缓存里的落点，`Unregistered` 是只在盘上
/// 找到、尚未采纳的文件。
enum ExistingTranscript {
    Known(PathBuf),
    Unregistered(PathBuf),
}

fn session_dir_of(file: &Path, session_id: &SessionId) -> PathBuf {
    let parent = file.parent().unwrap_or_else(|| Path::new(""));
    if is_agent_file_name(file) && parent.file_name().is_some_and(|name| name == SUBAGENTS_DIR) {
        let project_dir = parent
            .parent()
            .and_then(Path::parent)
            .unwrap_or_else(|| Path::new(""));
        return project_dir.join(session_id.as_str());
    }
    parent.join(session_id.as_str())
}

/// 文件名是否为子代理转录 `agent-*.jsonl`。
fn is_agent_file_name(file: &Path) -> bool {
    file.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("agent-") && name.ends_with(TRANSCRIPT_SUFFIX))
}

/// 子代理会话转录的父会话 ID：`{project_dir}/{parent_session_id}/subagents/agent-{session_id}.jsonl`
/// 里的目录名。
///
/// 不是该形态（旧 fork 形态、或文件名不是这条会话自己的 ID）时返回 `None`：断言打开只认新形态，
/// 旧形态按「不属于该父会话」处理。
fn sub_session_parent<'a>(file: &'a Path, session_id: &SessionId) -> Option<&'a str> {
    let name = file.file_name()?.to_str()?;
    if name != format!("agent-{}{TRANSCRIPT_SUFFIX}", session_id.as_str()) {
        return None;
    }
    let subagents = file.parent()?;
    if subagents.file_name()?.to_str()? != SUBAGENTS_DIR {
        return None;
    }
    subagents.parent()?.file_name()?.to_str()
}

/// 删除栅栏命中时丢弃本次调用刚建出来的子代理文件（`file` = `{dir}/subagents/agent-{id}.jsonl`），
/// 连带清掉它所在的空目录：`subagents/` 与会话目录。只删得动**空**目录——里面还有别的子代理文件
/// 时 `remove_dir` 失败、原样保留。每一步都尽力而为：删除方可能已经把其中一部分清掉了。
fn discard_created_agent_file(session_id: &SessionId, file: &Path) {
    if let Err(error) = fs::remove_file(file) {
        log_cleanup_failure(session_id, file, &error);
    }
    let Some(subagents) = file.parent() else {
        return;
    };
    if fs::remove_dir(subagents).is_ok()
        && let Some(session_dir) = subagents.parent()
        // 只有旧形态（`{sid}/subagents/`）的父目录才是这个会话自己的目录；
        // 新形态（`{parent}/subagents/`）的父目录属于父会话，不能连带删除。
        && session_dir.file_name().and_then(|name| name.to_str()) == Some(session_id.as_str())
        && let Err(error) = fs::remove_dir(session_dir)
    {
        log_cleanup_failure(session_id, session_dir, &error);
    }
}

/// 删除栅栏命中后"尽力删除"失败：只记文件名与稳定的错误类别，不记全路径与错误原文。
fn log_cleanup_failure(session_id: &SessionId, path: &Path, error: &std::io::Error) {
    agent_telemetry::event!(
        Warn,
        "created_transcript_file_cleanup_failed",
        session_id = session_id.as_str(),
    );
    tracing::warn!(
        target: LOG_TARGET,
        session_id = session_id.as_str(),
        file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default(),
        error.type = io_error_type(error),
        "created_transcript_file_cleanup_failed"
    );
}

/// `io::ErrorKind` 的稳定字符串分类：日志里只出现类别，不出现错误原文。
fn io_error_type(error: &std::io::Error) -> &'static str {
    match error.kind() {
        std::io::ErrorKind::NotFound => "not_found",
        std::io::ErrorKind::PermissionDenied => "permission_denied",
        std::io::ErrorKind::AlreadyExists => "already_exists",
        std::io::ErrorKind::DirectoryNotEmpty => "directory_not_empty",
        _ => "other",
    }
}

/// `select` / `key_values` / `range` 三个过滤条件同时满足，且不被 `skip_file_history_snapshots` 丢弃
/// （R34：开启时 FileHistorySnapshot 条目一律剔除）。
/// 把 `read_events` 的类型过滤与快照跳过下推成流式读取参数，让未被选中的现代行在解析前就被剔除。
///
/// `key_values` / 区间 / `limit` / 方向不在此处施加：流固定正向读回全部选中记录，
/// 收齐后再由 `passes_filters` 与 `apply_limit_owned` 处理（行为与不推下时完全一致）。
fn stream_params_for(params: &ReadParams) -> ReadStreamParams {
    // 正向且 `key_values` 为空时区间可安全下推：流按修订过滤，收齐后再按同一条件重放，
    // 非零起点读取因此能利用反向尾部优化；反向与带 key 过滤的读仍收齐后处理。
    let forward_keyless =
        matches!(params.direction, ReadDirection::Forward) && params.key_values.is_none();
    let range = if forward_keyless {
        ReadRange {
            from: params.range.from,
            to: params.range.to,
            limit: None,
        }
    } else {
        Default::default()
    };
    let limit = if forward_keyless && params.range.from == 0 && params.range.to.is_none() {
        params.limit.or(params.range.limit)
    } else {
        None
    };
    ReadStreamParams {
        select: params.select.clone(),
        key_values: None,
        range,
        limit,
        direction: ReadDirection::Forward,
        skip_file_history_snapshots: params.opts.skip_file_history_snapshots,
    }
}

fn passes_filters(record: &EntryRecord, params: &ReadParams) -> bool {
    let selected = params
        .select
        .as_ref()
        .is_none_or(|types| entry_type(&record.entry).is_some_and(|kind| types.contains(&kind)));
    let keyed = params.key_values.as_ref().is_none_or(|filter| {
        filter
            .key_values
            .iter()
            .all(|(key, value)| record.entry.get(key) == Some(value))
    });
    let in_range = record.revision >= params.range.from
        && params.range.to.is_none_or(|to| record.revision <= to);
    let snapshot_skipped = params.opts.skip_file_history_snapshots
        && entry_type(&record.entry) == Some(EntryType::FileHistorySnapshot);
    selected && keyed && in_range && !snapshot_skipped
}

/// 应用 `limit`（`params.limit` 优先于 `range.limit`）与方向：Forward 取前 n、Backward 取后 n；
/// 结果保持修订升序。
fn apply_limit_owned(records: &mut Vec<EntryRecord>, params: &ReadParams) {
    let Some(limit) = params.limit.or(params.range.limit) else {
        return;
    };
    let limit = limit as usize;
    if records.len() <= limit {
        return;
    }
    match params.direction {
        ReadDirection::Forward => records.truncate(limit),
        ReadDirection::Backward => {
            let keep_from = records.len() - limit;
            records.drain(..keep_from);
        }
    }
}

/// 目标所属的会话 ID：三个目标变体都带会话归属。
fn session_of(target: &TranscriptTarget) -> &SessionId {
    match target {
        TranscriptTarget::Session(session_id) => session_id,
        TranscriptTarget::SubSession { session_id, .. } => session_id,
        TranscriptTarget::Agent { session_id, .. } => session_id,
    }
}

fn new_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn receipt_for(
    session_id: &SessionId,
    revision: Revision,
    uuid: impl Into<String>,
) -> AppendReceipt {
    AppendReceipt {
        entry_seq: revision,
        revision,
        receipt_id: format!("{session_id}:{revision}"),
        uuid: uuid.into(),
    }
}

fn unavailable(session_id: &SessionId) -> TranscriptError {
    TranscriptError::BackendUnavailable {
        session_id: session_id.as_str().to_owned(),
    }
}

/// 文件第一条条目没有声明当前格式版本（或是别的版本）：按损坏处理，拒绝读写。
fn unsupported_format(session_id: &SessionId, found: Option<u64>) -> TranscriptError {
    TranscriptError::BackendError {
        session_id: session_id.as_str().to_owned(),
        reason: format!("unsupported transcript format version: {found:?}"),
    }
}

fn delete_fenced(session_id: &SessionId) -> TranscriptError {
    TranscriptError::DeleteFenced {
        session_id: session_id.as_str().to_owned(),
    }
}

fn io_error(session_id: &SessionId, reason: impl fmt::Display) -> TranscriptError {
    TranscriptError::IoError {
        session_id: session_id.as_str().to_owned(),
        reason: reason.to_string(),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/transcript_jsonl/store/tests.rs"]
mod tests;
