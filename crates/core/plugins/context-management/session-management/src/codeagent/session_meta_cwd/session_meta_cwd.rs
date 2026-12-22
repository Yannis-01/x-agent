//! `session-meta-cwd` 的核心：`cd` 切换会话的工作目录。
//!
//! `cd` 的流程按 AR-CW-01..05：同一会话串行排队 → 目标目录校验（纯盘符规范化、消解 `.`/`..`、
//! 同目录幂等）→ 信任判断 → 转录 `flush` 与迁移 → `session.change_cwd` → 把新目录写入 session-meta →
//! 改绑事件作用域 → 发 `session-management/session/cwd_change`。迁移失败时会话保持原目录、**不调**
//! `change_cwd`，因此不存在"目录已改、转录没搬"的中间状态；session-meta 写入失败或作用域改绑失败时
//! 把目录、转录与已写入的 cwd 元数据一起回滚到原处，保持原绑定并允许重试。
//!
//! 发布的事件只陈述"会话的工作目录已切换"，不针对任何消费方：需要响应的插件自行订阅
//! `session-management/session/cwd_change`，并发布各自领域的事件。
//!
//! 工作目录的元数据记录（写入方 `session-meta-cwd`，字段 `cwd`，值为路径字符串）有两个写入时机：
//! - 会话创建：`session-management/session-meta/create` 钩子（由 `session-management/session/created` 触发）里把会话当前的工作目录写入；
//! - `cd`：目录切换成功后写入新目录。
//!
//! 关闭持久化的会话没有可落盘的元数据事实，两个时机都跳过。
//!
//! cwd 是 session 自身的属性（AR-CW-06）：本插件不保存工作目录，读写一律经 `SessionService`
//! （`get_cwd` / `change_cwd` / `get_session` / `open_session`），转录迁移经 `TranscriptService`
//! （`flush` → `relocate_transcript`），元数据记录经 `SessionMetaService`。
//!
//! 四个端口可注入，装配见 `plugin/codeagent/session_meta_cwd.rs`：
//! - [`CwdEventSink`]：`cd` 完成后的事件出口（`ctx.emit` 发布 `session-management/session/cwd_change`，测试用记录型假件）；
//! - [`CwdClock`]：`cd` 的耗时日志使用的时钟（默认 [`SystemClock`]）；
//! - [`DirectoryTrust`]：目标目录是否已受用户信任（生产实现是 `workspace_management` 的
//!   `WorkspaceService`；缺席或查询失败按未受信任处理）；
//! - [`CwdScopeSwitch`]：`cd` 成功后把会话的事件作用域改绑到新目录（生产实现读宿主的事件作用域
//!   注册表；缺席时 `cd` 不改绑）；改绑失败是 `cd` 失败，业务层回滚目录、转录与元数据。
//!
//! 信任判断（AR-CW-04）：目录校验之后、幂等判定与任何副作用之前判定目标目录是否受信任。
//! `trust=Some(false)` 且目标目录未受信任时返回 [`CwdError::NotTrusted`]（HTTP 403），不 flush、
//! 不迁移、不改目录、不写 session-meta、不发事件；`trust=Some(true)` 时把目标目录登记为受信任
//! 并继续；`trust=None` 不拦截（保持向后兼容，信任由上层决定）。结果与事件里的 `trusted` 为
//! 切换后目标目录是否受信任。

use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use context_management_contracts::BoxFuture;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::service::session_meta::SessionMetaService;
use context_management_contracts::session::session_meta::{
    MetaError, MetaValue, SetSessionMetaParams,
};
use context_management_contracts::session::session_meta_cwd::{
    CwdChange, CwdChangeKind, CwdError, SessionCwdChangePayload, SessionMetaCwdApi,
};
use context_management_contracts::session::{
    SessionError, SessionInfo, SessionResponse, SessionTime,
};
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::transcript::transcript::TranscriptError;
use core_contracts::SessionId;

use crate::codeagent::workspace_trust::{DirectoryTrust, directory_trusted, trust_directory};

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session_meta_cwd";

/// 工作目录在 session-meta 里的写入方插件名。
pub const PLUGIN_NAME: &str = crate::codeagent::session::codec::CWD_META_PLUGIN;

/// 工作目录在 session-meta 里的字段名。
pub const CWD_FIELD: &str = crate::codeagent::session::codec::CWD_META_FIELD;

/// `cd` 完成后的事件出口：生产实现经 Cordis `ctx.emit` 发布 `session-management/session/cwd_change`，
/// 测试用记录型假件。事件以 `EventEnvelope` 包裹，会话标识单独传入，业务属性不带 `session_id`。
///
/// 发布失败只记日志、不影响 `cd` 结果：目录已经切换完成，订阅方的失败不应让调用方重试迁移。
pub trait CwdEventSink: Send + Sync {
    /// 发布 `session-management/session/cwd_change`：会话的工作目录已从 `previous_directory` 切到 `directory`。
    fn directory_changed(&self, session_id: &SessionId, payload: SessionCwdChangePayload);

    /// 同步刷新出口：发布 `session-management/session/cwd_change_sync` 并等待所有订阅方完成。
    ///
    /// 只有需要在操作返回前完成刷新的业务方订阅该事件；默认实现为空操作（异步出口已经发送）。
    fn directory_changed_sync<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _payload: SessionCwdChangePayload,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

/// `cd` 的耗时日志使用的时钟；测试可注入固定时刻。
pub trait CwdClock: Send + Sync {
    /// 当前时刻。
    fn now(&self) -> Instant;
}

/// `cd` 成功后把会话的事件作用域改绑到新目录的端口。
///
/// 事件作用域由会话所有者在登记时建立、绑定在会话的真实工作目录上（worktree 的临时切换不改绑），
/// 本插件只声明"会话换到了新工作区"这个动作，改绑怎么落地由宿主决定：生产实现读宿主的
/// `EventScopeRegistry`，测试用记录型假件。宿主没有作用域注册表（例如没有传输适配器）时不注入，
/// `cd` 照常完成、不改绑。
///
/// 返回 `Err` 表示改绑失败且原绑定保持有效；业务层据此回滚目录、转录与元数据并让 `cd` 返回错误。
pub trait CwdScopeSwitch: Send + Sync {
    /// 把 `session_id` 的事件作用域从原工作区改绑到 `directory`；失败时保持原绑定。
    fn switch_workspace(&self, session_id: &SessionId, directory: &Path) -> Result<(), String>;
}

/// 生产时钟。
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl CwdClock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// 同一会话的 `cd` 串行执行的口令（AR-CW-01）。
type SessionLock = Arc<tokio::sync::Mutex<()>>;

/// `session-meta-cwd` 的业务实现。
///
/// 会话与转录的读写全部经 [`SessionService`] 与 [`TranscriptService`]；本结构只维护 `cd` 所需的
/// 运行时状态：per-session 串行锁表与时钟。
///
/// 克隆共享同一份状态（锁表）：插件适配层需要一份交给服务、一份交给会话删除事件的监听器。
#[derive(Clone)]
pub struct SessionMetaCwd {
    session: Arc<SessionService>,
    transcript: Arc<TranscriptService>,
    meta: Arc<SessionMetaService>,
    events: Arc<dyn CwdEventSink>,
    clock: Arc<dyn CwdClock>,
    /// 目标目录的信任判定；`None` 表示宿主没有提供信任来源，按未受信任处理。
    trust: Option<Arc<dyn DirectoryTrust>>,
    /// `cd` 成功后的事件作用域改绑；`None` 表示宿主没有作用域注册表，`cd` 不改绑。
    scope: Option<Arc<dyn CwdScopeSwitch>>,
    /// per-session 串行锁（对应设计里的 `cdMutexMap`）：同会话请求排队，队内某项失败不阻塞
    /// 后续排队项（互斥锁在本项结束时释放，下一项照常执行）。
    locks: Arc<Mutex<HashMap<SessionId, SessionLock>>>,
}

impl SessionMetaCwd {
    /// 装配业务实现：会话、转录、会话元数据、事件出口与时钟都由插件适配层传入。
    ///
    /// 信任端口经 [`SessionMetaCwd::with_directory_trust`] 接入；不接入时按「未受信任」处理，
    /// `trust=true` 无法登记信任，显式 `trust=false` 会被拒绝。
    pub fn new(
        session: Arc<SessionService>,
        transcript: Arc<TranscriptService>,
        meta: Arc<SessionMetaService>,
        events: Arc<dyn CwdEventSink>,
        clock: Arc<dyn CwdClock>,
    ) -> Self {
        Self {
            session,
            transcript,
            meta,
            events,
            clock,
            trust: None,
            scope: None,
            locks: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// 接入目标目录的信任判定端口；`None` 与不接入同义（按未受信任处理）。
    pub fn with_directory_trust(mut self, trust: Option<Arc<dyn DirectoryTrust>>) -> Self {
        self.trust = trust;
        self
    }

    /// 接入 `cd` 后的事件作用域改绑端口；`None` 与不接入同义（`cd` 不改绑）。
    pub fn with_scope_switch(mut self, scope: Option<Arc<dyn CwdScopeSwitch>>) -> Self {
        self.scope = scope;
        self
    }

    /// 回收某个会话的串行锁槽位：会话删除事件到达后调用，锁表不随会话数无限增长。
    ///
    /// 持锁中的请求不受影响——它已经拿着 `Arc<Mutex>` 的克隆执行，槽位被移除后新请求会拿到一把
    /// 新的锁；本会话的删除已经发生，不存在"旧锁与新锁同时改同一会话"的窗口。
    pub fn forget_session(&self, session_id: &SessionId) {
        self.locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(session_id);
    }

    /// 取本会话的串行锁；首次出现时新建。
    /// 槽位在会话删除事件里由 [`SessionMetaCwd::forget_session`] 回收。
    fn session_lock(&self, session_id: &SessionId) -> SessionLock {
        let mut locks = self
            .locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(
            locks
                .entry(session_id.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    /// `cd` 的实现（调用方已按会话串行排队）。
    async fn set_cwd_locked(
        &self,
        session_id: &SessionId,
        target_dir: PathBuf,
        trust: Option<bool>,
    ) -> Result<CwdChange, CwdError> {
        let started = self.clock.now();
        // AR-CW-02：目录校验（纯盘符先规范化，再要求绝对路径、存在且是目录）。
        let directory = validate_cd_target(target_dir).await?;
        // AR-CW-04：显式拒绝未受信任目录，或在声明信任时把目录登记为受信任。判定放在幂等判定与
        // 任何副作用之前：被拒绝时不得 flush、迁移、改目录或发事件。
        let trusted = self.resolve_target_trust(&directory, trust).await?;
        // 会话是否存在、当前在哪个目录：幂等判定与原目录回填都用它。
        let current = self.cwd_of(session_id).await?;
        if same_directory(&current, &directory) {
            // 目标即当前目录：幂等成功，不迁移、不调 change_cwd、不重复发重载事件。
            let session = self.enrich_session(session_id, &directory).await;
            return Ok(CwdChange {
                session,
                previous_directory: current,
                directory,
                trusted,
            });
        }
        // AR-CW-03：先 flush 落盘再迁移；任一步失败都保持原目录、不调 change_cwd。
        self.flush_transcript(session_id).await?;
        self.relocate_transcript(session_id, &directory).await?;
        let previous_directory = match self.session.api.change_cwd(session_id, directory.clone()) {
            Ok(previous) => previous,
            Err(error) => {
                let failure = match error {
                    // 迁移已经完成、会话却查不到：与 get_cwd 一致按会话不存在报错。
                    SessionError::NotFound => CwdError::NotFound,
                    other => CwdError::Migration(format!("session cwd update failed: {other:?}")),
                };
                return Err(self
                    .relocate_back(session_id, &current, failure, "session cwd update failed")
                    .await);
            }
        };
        // 目录已切换：把新目录记入 session-meta。写入失败时把目录与转录一起回滚，不留"目录已改、
        // 记录仍是旧值"的状态。
        let wrote_metadata = match self.record_switch(session_id, &directory).await {
            Ok(wrote) => wrote,
            Err(error) => return Err(self.roll_back_switch(session_id, &current, error).await),
        };
        // 目录已切换（含 session-meta 记录）：把会话的事件作用域改绑到新目录，之后发布的目录变更
        // 事件与后续事件都归属新工作区。改绑失败是切换失败：回滚目录、转录与元数据，保持原绑定，
        // 不发事件，让调用方可以重试。
        if let Some(scope) = &self.scope {
            if let Err(error) = scope.switch_workspace(session_id, &directory) {
                agent_telemetry::event!(
                    Warn,
                    "session_cwd_scope_switch_failed",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    "error.type" = "workspace_switch",
                    "session_cwd_scope_switch_failed"
                );
                return Err(self
                    .roll_back_scope_switch(session_id, &current, wrote_metadata, error)
                    .await);
            }
        }
        // 目录已切换（含 session-meta 记录）：先发布异步通知给所有订阅方，再派发同步刷新事件并
        // 等待订阅方完成；慢副作用只订阅异步事件，需要返回前一致的业务方按需订阅同步事件。
        let payload = SessionCwdChangePayload {
            kind: CwdChangeKind::SessionDirectory,
            previous_directory: previous_directory.clone(),
            directory: directory.clone(),
            trusted,
        };
        self.events.directory_changed(session_id, payload.clone());
        self.events
            .directory_changed_sync(session_id, payload)
            .await;
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        agent_telemetry::event!(
            Info,
            "session_cwd_changed",
            session_id = session_id.as_str()
        );
        tracing::info!(
            target: LOG_TARGET,
            session_id = session_id.as_str(),
            trusted,
            elapsed_ms,
            "session_cwd_changed"
        );
        let session = self.enrich_session(session_id, &directory).await;
        Ok(CwdChange {
            session,
            previous_directory,
            directory,
            trusted,
        })
    }

    /// 解析目标目录的信任状态并落实调用方的声明。
    ///
    /// - `Some(false)` 且目标未受信任：拒绝（403），不产生副作用；
    /// - `Some(true)` 且目标未受信任：登记为受信任，成功后 `trusted=true`；
    /// - `None`：不拦截，也不写信任，返回信任存储的真实判定。
    async fn resolve_target_trust(
        &self,
        directory: &Path,
        trust: Option<bool>,
    ) -> Result<bool, CwdError> {
        let trusted = directory_trusted(self.trust.as_deref(), directory).await;
        match trust {
            Some(false) if !trusted => Err(CwdError::NotTrusted(directory.to_path_buf())),
            Some(true) if !trusted => {
                match trust_directory(self.trust.as_deref(), directory).await {
                    Ok(()) => Ok(true),
                    Err(error) => {
                        agent_telemetry::event!(Warn, "session_cwd_trust_register_failed");
                        tracing::warn!(
                            target: LOG_TARGET,
                            reason = error.reason(),
                            "session_cwd_trust_register_failed"
                        );
                        Ok(false)
                    }
                }
            }
            _ => Ok(trusted),
        }
    }

    /// 会话的当前工作目录。会话尚未登记时先从存储恢复：404 只表示"全局扫描未命中"，
    /// 服务重启后还没有被客户端恢复的会话同样要能切换目录。
    async fn cwd_of(&self, session_id: &SessionId) -> Result<PathBuf, CwdError> {
        match self.session.api.get_cwd(session_id) {
            Ok(cwd) => Ok(cwd),
            Err(SessionError::NotFound) => {
                self.session
                    .api
                    .open_session(session_id, None, None)
                    .await
                    .map_err(cwd_error)?;
                self.session.api.get_cwd(session_id).map_err(cwd_error)
            }
            Err(error) => Err(cwd_error(error)),
        }
    }

    /// 转录落盘：`flush` 失败即中断 `cd`（保持原目录）。
    async fn flush_transcript(&self, session_id: &SessionId) -> Result<(), CwdError> {
        if self.persistence_disabled(session_id)? {
            // 会话禁用持久化：本来就没有转录文件，跳过落盘。
            return Ok(());
        }
        match self.transcript.api.flush(session_id).await {
            Ok(()) => Ok(()),
            // 会话明示持久化却找不到转录后端：这是真的不可用，不能当作"没有转录"放行。
            Err(TranscriptError::BackendUnavailable { .. }) => {
                agent_telemetry::event!(
                    Warn,
                    "session_cwd_transcript_flush_backend_unavailable",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    "session_cwd_transcript_flush_backend_unavailable"
                );
                Err(CwdError::Migration(
                    "transcript backend is unavailable for a persistent session".into(),
                ))
            }
            Err(error) => Err(CwdError::Migration(format!(
                "transcript flush failed: {error:?}"
            ))),
        }
    }

    /// 转录迁移：把会话主文件与子代理目录搬到新项目目录。
    async fn relocate_transcript(
        &self,
        session_id: &SessionId,
        directory: &Path,
    ) -> Result<(), CwdError> {
        if self.persistence_disabled(session_id)? {
            // 禁用持久化的会话没有转录可搬。
            return Ok(());
        }
        match self
            .transcript
            .api
            .relocate_transcript(session_id, directory)
            .await
        {
            Ok(()) => Ok(()),
            Err(TranscriptError::BackendUnavailable { .. }) => {
                agent_telemetry::event!(
                    Warn,
                    "session_cwd_transcript_relocate_backend_unavailable",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    "session_cwd_transcript_relocate_backend_unavailable"
                );
                Err(CwdError::Migration(
                    "transcript backend is unavailable for a persistent session".into(),
                ))
            }
            Err(error) => Err(CwdError::Migration(format!(
                "transcript relocation failed: {error:?}"
            ))),
        }
    }

    /// 会话是否禁用持久化；查询失败（会话消失）按会话不存在上报。
    fn persistence_disabled(&self, session_id: &SessionId) -> Result<bool, CwdError> {
        self.session
            .api
            .is_persistence_disabled(session_id)
            .map_err(|error| match error {
                SessionError::NotFound => CwdError::NotFound,
                other => CwdError::Migration(format!(
                    "session persistence flag is unreadable: {other:?}"
                )),
            })
    }

    /// 目录切换后把新目录写入 session-meta；关闭持久化的会话没有可落盘的元数据事实，跳过。
    async fn record_switch(
        &self,
        session_id: &SessionId,
        directory: &Path,
    ) -> Result<bool, MetaError> {
        if self.persistence_disabled(session_id).unwrap_or(false) {
            return Ok(false);
        }
        self.write_cwd(session_id, directory).await.map(|()| true)
    }

    /// 元数据里已有的工作目录：键不存在、值不是字符串或读取失败时都按「未知」返回 `None`，
    /// 让调用方照常写入而不是被一次读失败挡住。
    async fn stored_cwd(&self, session_id: &SessionId) -> Option<PathBuf> {
        let value = self
            .meta
            .api
            .get_session_meta(session_id, PLUGIN_NAME, CWD_FIELD)
            .await
            .ok()??;
        match value {
            MetaValue::String(directory) => Some(PathBuf::from(directory)),
            _ => None,
        }
    }

    /// 以本插件身份把 `directory` 写入 session-meta 的 [`CWD_FIELD`] 字段，值取路径的字符串形式。
    ///
    /// 用离线写入：`cd` 可能是会话在本进程里的第一次活动（先从存储恢复再切换），不依赖
    /// session-meta 里的活跃登记。
    async fn write_cwd(&self, session_id: &SessionId, directory: &Path) -> Result<(), MetaError> {
        let params = SetSessionMetaParams {
            session_id: session_id.clone(),
            plugin_name: PLUGIN_NAME.to_owned(),
            name: CWD_FIELD.to_owned(),
            value: MetaValue::String(directory.to_string_lossy().into_owned()),
            operation_id: None,
            expected_revision: None,
            expected_metadata_projection_revision: None,
        };
        self.meta
            .api
            .set_session_meta_detached(params)
            .await
            .map(|_| ())
    }

    /// `session-management/session-meta/create` 钩子：把会话当前的工作目录写入 session-meta。
    ///
    /// 与 `cd` 共用会话串行锁：这里读到的一定是写入时刻的当前目录，不会用一个过期的创建目录
    /// 覆盖 `cd` 刚写入的新目录。读不到工作目录（会话只带工作区标识，或已经不存在）、关闭持久化、
    /// 写入失败都只记日志：写入在监听器里完成，发布 `session-management/session/created` 的一方不等它，也不因它失败。
    pub async fn on_session_created(&self, session_id: &SessionId) {
        self.record_current_cwd(session_id).await;
    }

    /// 会话落盘后的第一条消息（`session-management/message/created`）：补写被跳过的 cwd 记录。
    ///
    /// 记录的是会话真实工作目录（`get_session_cwd`），不是 worktree 的临时运行时目录；按值比对，
    /// 已有相同记录时什么都不写。
    pub async fn on_session_message(&self, session_id: &SessionId) {
        self.record_current_cwd(session_id).await;
    }

    /// 串行地把会话的真实工作目录按值比对写入 session-meta。
    ///
    /// 使用 `get_session_cwd` 而不是 `get_cwd`：`cd` 更新真实目录，`change_current_cwd`（worktree
    /// 临时切换）只改运行时当前目录，不应把 worktree 路径写成持久 `cwd` 事实。
    async fn record_current_cwd(&self, session_id: &SessionId) {
        let lock = self.session_lock(session_id);
        let _serial = lock.lock().await;
        let Ok(directory) = self.session.api.get_session_cwd(session_id) else {
            return;
        };
        if self.persistence_disabled(session_id).unwrap_or(false) {
            return;
        }
        if self.stored_cwd(session_id).await.as_deref() == Some(directory.as_path()) {
            return;
        }
        if let Err(error) = self.write_cwd(session_id, &directory).await {
            agent_telemetry::event!(
                Warn,
                "session_cwd_meta_create_write_failed",
                session_id = session_id.as_str(),
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "error.type" = crate::diagnostics::meta_error_type(&error),
                "session_cwd_meta_create_write_failed"
            );
        }
    }

    /// session-meta 写入失败后的回滚：先把会话目录改回 `previous_directory`，再把转录搬回原处。
    ///
    /// 目录没能改回时不再搬转录：此时会话与转录都还在新目录，保持这一致的状态并如实上报。
    async fn roll_back_switch(
        &self,
        session_id: &SessionId,
        previous_directory: &Path,
        cause: MetaError,
    ) -> CwdError {
        const SUMMARY: &str = "session cwd meta write failed";
        let failure = CwdError::Migration(format!("{SUMMARY}: {cause:?}"));
        self.restore_switch_after_failure(
            session_id,
            previous_directory,
            failure,
            SUMMARY,
            "session_cwd_meta_rollback_directory_failed",
        )
        .await
    }

    /// 作用域改绑失败后的回滚：按需恢复 cwd 元数据，再把目录与转录改回原目录。
    async fn roll_back_scope_switch(
        &self,
        session_id: &SessionId,
        previous_directory: &Path,
        wrote_metadata: bool,
        cause: String,
    ) -> CwdError {
        const SUMMARY: &str = "session scope rebind failed";
        let mut failure = CwdError::Migration(format!("{SUMMARY}: {cause}"));
        if wrote_metadata && let Err(error) = self.write_cwd(session_id, previous_directory).await {
            agent_telemetry::event!(
                Warn,
                "session_cwd_scope_meta_rollback_failed",
                session_id = session_id.as_str(),
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "error.type" = crate::diagnostics::meta_error_type(&error),
                "session_cwd_scope_meta_rollback_failed"
            );
            failure = CwdError::Migration(format!(
                "{SUMMARY} and session-meta could not be restored: {error:?}"
            ));
        }
        self.restore_switch_after_failure(
            session_id,
            previous_directory,
            failure,
            SUMMARY,
            "session_cwd_scope_rollback_directory_failed",
        )
        .await
    }

    /// 失败回滚的公共收尾：先改回会话目录，再把转录搬回原处。
    async fn restore_switch_after_failure(
        &self,
        session_id: &SessionId,
        previous_directory: &Path,
        failure: CwdError,
        summary: &str,
        directory_rollback_log: &str,
    ) -> CwdError {
        if let Err(error) = self
            .session
            .api
            .change_cwd(session_id, previous_directory.to_path_buf())
        {
            agent_telemetry::event!(
                Warn,
                "session_cwd_rollback_directory_failed",
                session_id = session_id.as_str(),
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                event = directory_rollback_log,
                "session_cwd_rollback_directory_failed"
            );
            return CwdError::Migration(format!(
                "{summary} and the directory could not be restored: {error:?}"
            ));
        }
        self.relocate_back(session_id, previous_directory, failure, summary)
            .await
    }

    /// 把已经搬走的转录搬回 `previous_directory` 对应的项目目录，让失败不留下"转录在新目录、
    /// 会话还在旧目录"的半迁移状态。
    ///
    /// 搬运成功时原样返回 `failure`；回滚本身失败时在 `summary` 之后附上搬运错误，便于定位。
    async fn relocate_back(
        &self,
        session_id: &SessionId,
        previous_directory: &Path,
        failure: CwdError,
        summary: &str,
    ) -> CwdError {
        let persisted = !self.persistence_disabled(session_id).unwrap_or(false);
        if persisted
            && let Err(error) = self
                .transcript
                .api
                .relocate_transcript(session_id, previous_directory)
                .await
        {
            agent_telemetry::event!(
                Warn,
                "session_cwd_relocate_rollback_failed",
                session_id = session_id.as_str(),
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "error.type" = crate::diagnostics::transcript_error_type(&error),
                "session_cwd_relocate_rollback_failed"
            );
            return CwdError::Migration(format!(
                "{summary} and the transcript relocation could not be rolled back: {error:?}"
            ));
        }
        failure
    }

    /// 用 `SessionApi::get_session` 富化 `cd` 返回的会话对象。
    ///
    /// 富化失败（转录读不出来）是有意的降级而非缺失实现：目录与转录迁移都已经完成，此时把 `cd`
    /// 报成失败会让调用方重试一次已经生效的迁移，所以降级为只带 id 与目录的最小对象并记 warn。
    async fn enrich_session(&self, session_id: &SessionId, directory: &Path) -> SessionResponse {
        match self.session.api.get_session(session_id).await {
            Ok(session) => session,
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "session_cwd_change_session_lookup_failed",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    "error.type" = crate::diagnostics::session_error_type(&error),
                    "session_cwd_change_session_lookup_failed"
                );
                SessionResponse {
                    info: SessionInfo {
                        id: session_id.clone(),
                        directory: directory.to_path_buf(),
                        project_id: String::new(),
                        version: None,
                        time: SessionTime::default(),
                        parent_id: None,
                        // 会话信息读不到时父子关系也未知：不猜形态。
                        parent_type: None,
                    },
                    title: None,
                    tag: None,
                    metadata: Default::default(),
                    file_size: None,
                    message_count: None,
                }
            }
        }
    }
}

impl SessionMetaCwdApi for SessionMetaCwd {
    fn set_cwd<'a>(
        &'a self,
        session_id: &'a SessionId,
        target_dir: PathBuf,
        trust: Option<bool>,
    ) -> BoxFuture<'a, Result<CwdChange, CwdError>> {
        Box::pin(async move {
            // AR-CW-01：同一会话的 `cd` 串行执行。
            let lock = self.session_lock(session_id);
            let _turn = lock.lock().await;
            self.set_cwd_locked(session_id, target_dir, trust).await
        })
    }
}

// ---- 私有辅助 ----

/// `cd` 目标校验：纯盘符规范化 → 绝对路径 → 存在 → 是目录 → 解析成规范写法（AR-CW-02）。
async fn validate_cd_target(target_dir: PathBuf) -> Result<PathBuf, CwdError> {
    require_existing_directory(target_dir).await
}

/// 绝对路径且是已存在的目录，返回它解析后的规范写法（不含 `.` / `..`）。
///
/// `metadata` 与解析都落在线程池上，不在异步执行器里做阻塞 IO。
async fn require_existing_directory(path: PathBuf) -> Result<PathBuf, CwdError> {
    let directory = normalize_bare_drive(path);
    // 非绝对路径不必碰磁盘：先拒掉，省一次系统调用。
    if !directory.is_absolute() {
        return Err(CwdError::InvalidDirectory(directory));
    }
    let checked = directory.clone();
    tokio::task::spawn_blocking(move || resolve_existing_directory(&checked))
        .await
        .map_err(|_| CwdError::InvalidDirectory(directory.clone()))?
        // 目标不存在或不可访问：都按目录非法上报，会话保持原目录。
        .ok_or(CwdError::InvalidDirectory(directory))
}

/// 现存目录的规范写法；不存在、不可访问或不是目录时返回 `None`。
fn resolve_existing_directory(path: &Path) -> Option<PathBuf> {
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_dir() {
        return None;
    }
    Some(resolve_directory(path))
}

/// 把目录解析成规范写法（AR-CW-02）：先按字面消解 `.` 与 `..`，字面结果不是现存目录时退回真实路径。
///
/// 字面消解与 shell 的逻辑工作目录一致，也不改写盘符、大小写与符号链接的写法：常规路径下它与真实
/// 路径相同，会话工作目录不会因为一次 `cd` 换一种拼写，`projects/{sanitize(cwd)}` 也不会把同一个
/// 目录拆成两份。只有符号链接后面接 `..` 时两者才可能不同，此时字面结果可能不是现存目录，退回
/// 真实路径，避免把会话落到不存在的目录上。
fn resolve_directory(directory: &Path) -> PathBuf {
    let lexical = lexical_directory(directory);
    if fs::metadata(&lexical).is_ok_and(|metadata| metadata.is_dir()) {
        return lexical;
    }
    match fs::canonicalize(directory) {
        Ok(real) => without_verbatim_prefix(real),
        Err(_) => lexical,
    }
}

/// 字面消解：去掉 `.` 与多余分隔符，`..` 回退一级；已经在根时 `..` 无操作，结果里不留 `..`。
fn lexical_directory(directory: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for component in directory.components() {
        match component {
            Component::CurDir => {}
            // 绝对路径从盘符或根开始，`..` 回退到根之后再往上按停在根处理。
            Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other),
        }
    }
    resolved
}

/// 去掉 Windows 规范路径上的 `\\?\` 与 `\\?\UNC\` 前缀；其他平台原样返回。
fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy().into_owned();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    text.strip_prefix(r"\\?\").map_or(path, PathBuf::from)
}

/// Windows 上纯盘符路径（`D:`）是"盘符相对路径"，语义是 D 盘的当前目录；设计规定先规范化为
/// 根目录 `D:\` 再校验。其他平台原样返回。
fn normalize_bare_drive(path: PathBuf) -> PathBuf {
    if !cfg!(windows) {
        return path;
    }
    let mut components = path.components();
    match (components.next(), components.next()) {
        // 只有一个盘符前缀、没有根目录：`D:` / `\\?\D:` → `D:\`。
        (Some(Component::Prefix(prefix)), None) => {
            let mut root = PathBuf::from(prefix.as_os_str());
            // `push` 一个只有根的分量会把路径截到根：`D:` → `D:\`。
            root.push(std::path::MAIN_SEPARATOR_STR);
            root
        }
        _ => path,
    }
}

/// 两个路径是否指向同一目录（`sameDirectory`）：按规范化形式比较，Windows 下折叠大小写。
///
/// 规范化失败（目录已被删除、无权限）时退化为原路径比较。
fn same_directory(left: &Path, right: &Path) -> bool {
    directory_key(left) == directory_key(right)
}

/// 目录比较用的规范键：规范化成功取规范路径，Windows 下折叠大小写。
fn directory_key(directory: &Path) -> PathBuf {
    let canonical = directory
        .canonicalize()
        .unwrap_or_else(|_| directory.to_path_buf());
    if cfg!(windows) {
        PathBuf::from(canonical.to_string_lossy().to_lowercase())
    } else {
        canonical
    }
}

/// 会话工作目录读写失败 → `cd` 错误。会话不存在按 `NotFound`，其余按迁移失败上报。
fn cwd_error(error: SessionError) -> CwdError {
    match error {
        SessionError::NotFound => CwdError::NotFound,
        other => CwdError::Migration(format!("session cwd is unavailable: {other:?}")),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_meta_cwd/tests.rs"]
mod tests;
