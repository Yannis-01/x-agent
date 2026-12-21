//! `session` 插件的会话生命周期：create/open/close、工作目录变更与消息重置的实现。
//!
//! `SessionApi` 的实现块只有一处（`session.rs`），那里把这些方法逐行转发到本模块的固有方法
//! [`Session::create`] / [`Session::open`] / [`Session::close`] / [`Session::change_cwd`] /
//! [`Session::reset_messages`]。关闭走的 dispose 链是 `session.rs` 的 [`Session::dispose`]。

use context_management_contracts::session::MessageExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use context_management_contracts::context::context_token_meter::PermissionMode;
use context_management_contracts::session::MessageWriteError;
use context_management_contracts::session::session::{
    CloseReport, CreateSessionParams, SessionCloseReason, SessionCreatedPayload,
    SessionDeletedPayload, SessionDirectory, SessionRestoreSource, SessionStateRestoredPayload,
    SessionTime,
};
use context_management_contracts::session::session_meta::SessionMetaLifecycle;
use context_management_contracts::session::{
    Message, ParentType, ResetMessagesError, SessionContext, SessionError, SessionHandle,
    SessionInfo,
};
use context_management_contracts::transcript::{
    EntryInput, EntryRecord, OperationKind, ReadChunk, ReadDirection, ReadParams, ReadStreamParams,
    TranscriptError, TranscriptSummary, TranscriptTarget,
};
use core_contracts::{SessionId, WorkspaceId};
use futures_util::StreamExt;
use serde_json::Value;
use std::collections::HashSet;
use std::time::UNIX_EPOCH;

use super::codec::{
    CwdMetaChange, InitInfo, Projected, cwd_meta_change, init_entry, is_legacy_init, op_entry,
    permission_mode_name, project, project_owned,
};
use super::ids::{APP_VERSION, generate_session_id, legacy_message_id};
use super::message_api::{live_entry, lock_target};
use super::message_store::{MessageStore, MessageStoreError, SlotId, SlotKind};
use super::queries::simplify_verbatim;
use super::registry::{SessionEntry, scope_cwd, workspace_cwd};
use super::replay::{
    OpKind, OpSpec, ReplayOptions, inline_record, legacy_boundary_op, parse_op, replay_owned,
};
use super::session::{Session, map_session_error, map_session_write_error};
use super::view_log::{Op, ViewLog};

/// 下一个会话代次：进程级单调计数器，首个代次为 1。
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

/// 创建/恢复期间已打开元数据门闩；成功时解除，失败/取消时同步撤销本次代次。
struct CreationGateGuard<'a> {
    lifecycle: &'a dyn SessionMetaLifecycle,
    session_id: SessionId,
    armed: bool,
    cleanup: Option<Box<dyn FnOnce() + Send + 'a>>,
}

impl Drop for CreationGateGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            if let Some(cleanup) = self.cleanup.take() {
                cleanup();
            }
            self.lifecycle.session_failed(&self.session_id);
        }
    }
}

impl Session {
    pub(super) async fn create(
        &self,
        params: CreateSessionParams,
    ) -> Result<SessionHandle, SessionError> {
        // 创建请求的参数原样转交给 `session-management/session/created` 的订阅方；typed 权限模式除外：
        // 权限插件监听的是公开参数，这里补一份公开名称，保持两侧模式一致。
        let mut params = params;
        let mut create_params = std::mem::take(&mut params.params);
        let parts = CreateParts::from(params);
        if let Some(mode) = parts.permission_mode
            && !create_params.contains_key("permission_mode")
        {
            create_params.insert(
                "permission_mode".to_owned(),
                Value::String(permission_mode_name(mode).to_owned()),
            );
        }
        self.validate_create(parts.session_id.as_ref(), parts.dispose_session_id.as_ref())?;
        self.ensure_unused(parts.session_id.as_ref(), parts.dispose_session_id.as_ref())
            .await?;
        let (entry, init) = self.plan_create(parts).await?;
        let context = entry.context.clone();
        let parent_type = entry.parent_type.unwrap_or_default();
        let generation = entry.generation;
        let disable_persistence = entry.disable_persistence;
        let session_id = context.session_id.clone();
        let _opening = self.inner.archive_gate.opening(&session_id)?;
        // ④ 同步登记：ID 已登记则拒绝，不登记半初始化条目。
        if self.register(entry)?.is_some() {
            return Err(already_registered());
        }
        self.register_created(
            session_id,
            context,
            parent_type,
            generation,
            disable_persistence,
            init,
            create_params,
        )
        .await
    }

    /// ② 切换场景 + 解析 id/权限/目录，构造待登记条目与 init 输入。
    async fn plan_create(
        &self,
        parts: CreateParts,
    ) -> Result<(SessionEntry, Option<EntryInput>), SessionError> {
        let CreateParts {
            session_id,
            cwd,
            workspace_id,
            parent_session_id,
            parent_type,
            permission_mode,
            dispose_session_id,
            disable_persistence,
        } = parts;
        // ② 工作目录：`directory` 可选，缺省回退 process.cwd()（设计 AR-SE-10；cd 实现设计 §4 同）。
        // `workspace` 是契约保留字段，只作为标识记录，不参与目录定位（会话数据管理 §session.get）。
        let cwd = resolve_cwd(cwd)?;
        let workspace = SessionDirectory {
            id: workspace_id,
            cwd: Some(cwd.clone()),
        };
        // 先销毁旧会话；旧会话未登记时无事发生。这里走 dispose 树（与设计的 disposeSession
        // 一致）：旧会话的下级同样不该留在注册表里。
        if let Some(previous) = dispose_session_id {
            self.dispose_tree(&previous, SessionCloseReason::Switch)
                .await;
        }
        let (created_at_ms, now) = self.now();
        // 未指定 ID 时分配 UUID v4；随机数取自注入的随机源。
        let session_id = session_id.unwrap_or_else(|| generate_session_id((self.inner.random)()));
        // ③ 权限模式缺省为 default。
        let permission_mode = permission_mode.unwrap_or(PermissionMode::Default);
        let init = self.build_init(
            &session_id,
            &cwd,
            permission_mode,
            workspace.id.as_ref(),
            parent_session_id.as_ref(),
            parent_type,
            &now,
            disable_persistence,
        );
        let generation = next_generation();
        let context = self.new_context(&session_id, workspace, &cwd, parent_session_id);
        let entry = NewSession {
            context,
            log: ViewLog::new(
                self.inner.config.swap_dir(&session_id),
                self.inner.config.swap_ram_budget(),
            ),
            generation,
            created_at_ms,
            permission_mode,
            disable_persistence,
            parent_type,
        }
        .into_entry();
        Ok((entry, init))
    }

    /// 新建会话的 init 条目（禁用持久化时不写）；`now` 取本次创建的时钟读数。
    #[allow(clippy::too_many_arguments, reason = "init 条目字段与创建入参一一对应")]
    fn build_init(
        &self,
        session_id: &SessionId,
        cwd: &Path,
        permission_mode: PermissionMode,
        workspace_id: Option<&WorkspaceId>,
        parent_session_id: Option<&SessionId>,
        parent_type: ParentType,
        now: &str,
        disable_persistence: bool,
    ) -> Option<EntryInput> {
        (!disable_persistence).then(|| {
            init_entry(
                session_id,
                cwd,
                permission_mode,
                workspace_id,
                parent_session_id,
                Some(parent_type),
                now,
            )
        })
    }

    /// 新建会话的上下文：创建时的工作目录与真实工作目录都等于本次 cwd，项目目录（数据所在目录）
    /// 由配置推导。
    pub(super) fn new_context(
        &self,
        session_id: &SessionId,
        workspace: SessionDirectory,
        cwd: &Path,
        parent_session_id: Option<SessionId>,
    ) -> SessionContext {
        SessionContext {
            session_id: session_id.clone(),
            workspace,
            original_cwd: cwd.to_path_buf(),
            session_project_dir: self.inner.config.session_project_dir(cwd),
            session_cwd: cwd.to_path_buf(),
            parent_session_id,
        }
    }

    /// ⓪ 创建前确认请求的 ID 尚未被占用：磁盘上已有转录的 ID 不能当新会话创建。
    ///
    /// `validate_create` 只看进程内注册表，而同一份转录可能在重启前落盘、或由兼容插槽承接：
    /// 放行后 `materialize` 会把 init 追加到既有转录末尾，旧消息、旧标题与旧元数据一起被沿用，
    /// 既不幂等也没报错。这里用会话端口的存在性判定补上这一步。
    ///
    /// `dispose_session_id` 等于请求 ID 是「销毁旧会话并复用 ID」的切换场景：旧会话正在被销毁，
    /// 不按已存在拒绝。
    async fn ensure_unused(
        &self,
        session_id: Option<&SessionId>,
        dispose_session_id: Option<&SessionId>,
    ) -> Result<(), SessionError> {
        let Some(requested) = session_id else {
            return Ok(());
        };
        if dispose_session_id == Some(requested) {
            return Ok(());
        }
        if self.session_exists(requested).await? {
            return Err(already_registered());
        }
        Ok(())
    }

    /// ① 校验入参：空 ID 与已登记的 ID 都拒绝，且不留下任何登记。
    fn validate_create(
        &self,
        session_id: Option<&SessionId>,
        dispose_session_id: Option<&SessionId>,
    ) -> Result<(), SessionError> {
        if session_id.is_some_and(SessionId::is_empty) {
            return Err(SessionError::InvalidInput(
                "session_id must not be empty".into(),
            ));
        }
        // ID 已登记、且不是本次要销毁的旧会话时立即拒绝：不让注定失败的请求先销毁旧会话。
        // ④ 登记时仍会原子地复查。
        if let Some(requested) = session_id
            && dispose_session_id != Some(requested)
            && self.registered_handle(requested)?.is_some()
        {
            return Err(already_registered());
        }
        Ok(())
    }

    /// ⑤ 写 init 条目并记下 uuid；失败只撤销本次登记，不发 `closed`（会话尚未发布）。
    fn creation_gate<'a>(
        &'a self,
        session_id: &SessionId,
        generation: u64,
    ) -> CreationGateGuard<'a> {
        let registry = &self.inner.registry;
        let pending = &self.inner.pending;
        let events = &self.inner.events;
        let cleanup_session = session_id.clone();
        CreationGateGuard {
            lifecycle: self.inner.meta.lifecycle.as_ref(),
            session_id: session_id.clone(),
            armed: true,
            cleanup: Some(Box::new(move || {
                if let Ok(mut registry) = registry.write()
                    && registry
                        .get(&cleanup_session)
                        .is_some_and(|entry| entry.generation == generation)
                {
                    registry.remove(&cleanup_session);
                }
                // 待落盘的 init 随登记一起撤销：失败的创建不留任何可落盘的痕迹。
                pending.forget(&cleanup_session);
                // 创建失败或 Future 被取消时撤销作用域；回调可能查会话，所以先释放注册表锁。
                events.release_scope(cleanup_session.as_str(), generation);
            })),
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "登记参数与调用方已解析的创建事实一一对应"
    )]
    async fn register_created(
        &self,
        session_id: SessionId,
        context: SessionContext,
        parent_type: ParentType,
        generation: u64,
        disable_persistence: bool,
        init: Option<EntryInput>,
        params: std::collections::BTreeMap<String, Value>,
    ) -> Result<SessionHandle, SessionError> {
        // 登记成功后立刻打开元数据门闩：此后到达的 `session-management/session-meta/create` 初值写入才被允许。
        self.inner.meta.lifecycle.session_opened(&session_id);
        let mut gate = self.creation_gate(&session_id, generation);
        // 作用域绑定在会话的真实工作目录上：worktree 的临时切换不改它；`cd` 之后由 session-meta-cwd
        // 在切换成功后改绑（同一代次内注册表不允许隐式改绑，改绑要先释放再以同代次绑定）。
        // 不落盘的会话同时把可见性声明为静默：它的事件不进入公开日志。
        self.inner
            .events
            .bind_scope(
                session_id.as_str(),
                scope_cwd(&context),
                generation,
                disable_persistence,
            )
            .map_err(SessionError::Internal)?;
        if let Some(init) = init {
            // 只登记待落盘的内存 transcript，不碰磁盘：首条 user 消息才创建会话文件（见 `PendingInits`）。
            self.inner.pending.defer(
                &session_id,
                workspace_cwd(&context).to_path_buf(),
                context.parent_session_id.clone(),
                init,
            );
        }
        gate.armed = false;
        // ⑥ 登记完成，发布 `created` 并等待订阅方：订阅方在创建返回前跑 hook、写会话消息，
        // 不等待会让首轮"读修订再追加"与它们并发抢修订。订阅方失败不外溢到发布方。
        let handle = SessionHandle {
            context,
            generation,
        };
        let cwd = handle
            .context
            .workspace
            .cwd
            .as_deref()
            .unwrap_or(Path::new(""))
            .to_path_buf();
        self.inner
            .events
            .created(
                &session_id,
                SessionCreatedPayload {
                    cwd,
                    params,
                    parent_session_id: handle.context.parent_session_id.clone(),
                    parent_type,
                },
            )
            .await;
        Ok(handle)
    }

    /// 登记一个没有转录的会话条目（不落盘分叉）并打开它的元数据门闩：绑定事件作用域、不写任何
    /// 转录文件、不发事件——调用方在登记成功之后自己发布 `session-management/session/created`，与落盘分叉保持同一
    /// 事件顺序（注册表里已有可读会话，再通知订阅方）。
    ///
    /// ID 已登记返回 `AlreadyExists`，本次登记随之撤销；作用域绑定失败按 `Internal` 报告。会话的
    /// 触发字段（代次、禁持久化开关）由调用方在条目里给出，本方法不改写它们。
    pub(super) fn register_in_memory(
        &self,
        entry: SessionEntry,
    ) -> Result<SessionHandle, SessionError> {
        let session_id = entry.context.session_id.clone();
        let context = entry.context.clone();
        let generation = entry.generation;
        let disable_persistence = entry.disable_persistence;
        if self.register(entry)?.is_some() {
            return Err(SessionError::AlreadyExists);
        }
        let mut gate = self.creation_gate(&session_id, generation);
        // 作用域绑定在会话的真实工作目录上；失败只撤销本次登记（条目尚未发布）。
        self.inner
            .events
            .bind_scope(
                session_id.as_str(),
                scope_cwd(&context),
                generation,
                disable_persistence,
            )
            .map_err(SessionError::Internal)?;
        self.inner.meta.lifecycle.session_opened(&session_id);
        gate.armed = false;
        Ok(SessionHandle {
            context,
            generation,
        })
    }

    pub(super) async fn open(
        &self,
        session_id: &SessionId,
        cwd: Option<PathBuf>,
        parent_session_id: Option<&SessionId>,
    ) -> Result<SessionHandle, SessionError> {
        let _opening = self.inner.archive_gate.opening(session_id)?;
        // ① 已登记：幂等返回其句柄，不重发事件，忽略 cwd 覆写。已标记 `disposed` 的条目正在
        //    销毁、即将从注册表移除，不交出它的句柄：按未登记（NotFound）处理。
        if let Some(handle) = self.registered_live_handle(session_id)? {
            return Ok(handle);
        }
        self.ensure_exists(session_id).await?;
        let restore_future = self.restore_streaming(
            session_id,
            parent_session_id,
            self.inner.config.swap_dir(session_id),
            self.inner.config.swap_ram_budget(),
        );
        let restored = match tokio::runtime::Handle::try_current() {
            Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
                tokio::task::block_in_place(|| handle.block_on(restore_future))?
            }
            _ => restore_future.await?,
        };
        let entry = self.restored_entry(session_id, restored, cwd, parent_session_id)?;
        let created_at_ms = entry.created_at_ms;
        let context = entry.context.clone();
        // 形态取转录 init 记录的 `parentType`；旧转录没有记录时保持未知，不按父会话反推。
        let parent_type = entry.parent_type;
        let generation = entry.generation;
        let disable_persistence = entry.disable_persistence;
        // 登记注册表。并发的 create/open 抢先登记了同一会话时幂等返回它的句柄，不重发事件。
        if let Some(existing) = self.register(entry)? {
            return Ok(existing);
        }
        let mut gate = self.creation_gate(session_id, generation);
        // 恢复同样由会话所有者绑定真实工作目录，SSE 无需读旧 SQL 行猜测它属于哪个 workspace。
        self.inner
            .events
            .bind_scope(
                session_id.as_str(),
                scope_cwd(&context),
                generation,
                disable_persistence,
            )
            .map_err(SessionError::Internal)?;
        // 恢复通知带上会话的工作目录和创建时刻，与 `get_session` 出自同一次读取。在开启新的
        // 元数据代次之前读取：此刻读到的是上一次运行留下的完整投影，读取失败按未知处理。
        // 创建时刻已从转录算出，不再为了一个时间戳把全部会话文件重新扫一遍；
        // 只有确实未知（0）时才回退查询（查询层会尝试摘要里的创建时间）。
        let created_at = if created_at_ms > 0 {
            Some(created_at_ms)
        } else {
            match self.get_session(session_id).await {
                Ok(session) => session.info.time.created,
                Err(_) => {
                    tracing::debug!(
                        target: super::session::LOG_TARGET,
                        session_id = session_id.as_str(),
                        error.type = "session_lookup_failed",
                        "session_restore_created_at_unavailable"
                    );
                    None
                }
            }
        };
        // 恢复同样开启新的元数据代次：门闩先于 `state_restored` 的异步重建，重建期间写入即可用。
        self.inner.meta.lifecycle.session_opened(session_id);
        gate.armed = false;
        // ⑤ 只发布 `state_restored` 并等待订阅方：恢复不是新建，不重发 `created`（否则
        //    `session-management/session-meta/create` 的初值逻辑会在每次恢复时覆盖已持久化的元数据）。订阅方在恢复
        //    返回前重放状态、跑 SessionStart hook，不等待会让首轮"读修订再追加"与它们并发抢修订。
        self.inner
            .events
            .state_restored(
                session_id,
                SessionStateRestoredPayload {
                    source: SessionRestoreSource::Open,
                    cwd: context
                        .workspace
                        .cwd
                        .as_deref()
                        .unwrap_or(Path::new(""))
                        .to_path_buf(),
                    created_at,
                    parent_session_id: context.parent_session_id.clone(),
                    parent_type,
                },
            )
            .await;
        Ok(SessionHandle {
            context,
            generation,
        })
    }

    /// ② 读取转录：读不到历史（无后端可路由）与确实没有历史都视为 NotFound。
    ///
    /// 这里读的是**模型视图**：`compact` op 照常替换它覆盖的区间，因此恢复出的消息列表与压缩后
    /// 的列表一致。`showPreCompactMessages` 不影响它——那份「压缩前也要在」的全量列表只用于
    /// `/message` 的展示读取（见 [`super::display`]），两者不是同一份数据。
    ///
    /// `parent_session_id` 是父会话断言：`Some` 时只在 `{父会话目录}/subagents/agent-{session_id}.jsonl`
    /// 定位，定位不到按 `NotFound` 处理，**不回落**按会话 ID 的全局扫描；`None` 时按会话 ID 两级定位。
    async fn read_history(
        &self,
        session_id: &SessionId,
        parent_session_id: Option<&SessionId>,
    ) -> Result<Vec<EntryRecord>, SessionError> {
        let params = ReadParams::default();

        // 父子关系由落点直接给出：给出断言就只认该父会话目录下的那一份文件，扫到别的父目录里的
        // 同名文件反而会把「不属于这个父会话」掩盖掉。
        let target = match parent_session_id {
            Some(parent) => TranscriptTarget::SubSession {
                session_id: session_id.clone(),
                parent_session_id: parent.clone(),
            },
            None => TranscriptTarget::Session(session_id.clone()),
        };
        match self
            .inner
            .transcript
            .api
            .read_events(&target, &params)
            .await
        {
            Ok(records) if records.is_empty() => Err(SessionError::NotFound),
            // 模型视图：`compact` op 照常替换它覆盖的区间，恢复出的消息列表与压缩后一致。
            Ok(records) => Ok(replay_owned(records, &ReplayOptions::default())),
            Err(TranscriptError::BackendUnavailable { .. }) => Err(SessionError::NotFound),
            Err(error) => Err(map_session_error(error)),
        }
    }

    fn restored_entry(
        &self,
        session_id: &SessionId,
        restored: Restored,
        cwd: Option<PathBuf>,
        parent_session_id: Option<&SessionId>,
    ) -> Result<SessionEntry, SessionError> {
        let Restored {
            init,
            entry_cwd,
            metadata_cwd,
            log,
            dropped_unreadable,
            created_at_ms,
            summary,
        } = restored;
        // 汇总后只记一条：恢复循环会遍历整份转录，逐条记录只会在高频读路径上刷屏。
        if dropped_unreadable > 0 {
            tracing::debug!(
                target: super::session::LOG_TARGET,
                session_id = session_id.as_str(),
                count = dropped_unreadable,
                kind = "unreadable_message",
                "transcript_entry_dropped_on_restore"
            );
        }
        let context = self.restored_context(
            session_id,
            &init,
            entry_cwd,
            metadata_cwd,
            cwd,
            parent_session_id,
        )?;
        // 创建时刻取转录里记录的首个写入时间，不能用本次恢复的时钟：否则每次恢复都会把
        // 会话"变新"。都没有可靠时间时记 0（未知），不伪造当前时刻。
        if created_at_ms == 0 {
            tracing::warn!(
                target: super::session::LOG_TARGET,
                session_id = session_id.as_str(),
                "session_created_at_unavailable"
            );
        }
        Ok(SessionEntry {
            context,
            log,
            summary,
            generation: next_generation(),
            created_at_ms,
            permission_mode: init
                .as_ref()
                .and_then(|info| info.permission_mode)
                .unwrap_or(PermissionMode::Default),
            disable_persistence: false,
            // 旧转录缺 `parentType` 时按独立会话处理：不随父会话关闭。
            parent_type: init.as_ref().and_then(|info| info.parent_type),
            disposed: false,
            write_lock: Arc::default(),
        })
    }

    /// 恢复出的上下文：工作目录覆写 → cwd 元数据事实 → init 记录 → 条目顶层 → 当前目录。
    ///
    /// 创建时的工作目录（`original_cwd`）取转录 init 条目记录的目录，不随之后的 `cd` 改变；当前
    /// 工作目录取转录里最后一次 cwd 元数据事实（`cd` 的结果），没有事实时回退记录目录，打开会话
    /// 时的覆写只改变它——覆写不参与数据目录推导。`workspaceID` 只按 init 条目恢复标识
    /// （`NOTE(workspace-reserved)`：工作区标识是契约保留字段，不参与目录定位）；转录没有任何
    /// 记录目录时按设计的缺省规则回退 process.cwd()（AR-SE-10）。
    ///
    /// 真实工作目录（`session_cwd`）与当前工作目录同源起算，之后只有 `cd` 改它：worktree 的临时
    /// 切换只改 `workspace.cwd`，因此恢复一个带活动 worktree 的会话后仍能读到真实所属目录。
    ///
    /// 数据目录（`session_project_dir`）按磁盘事实推导：`cd` 把握手与会话目录迁到新项目目录，
    /// 因此取最后一次 cwd 元数据事实的目录；没有事实的旧转录取 init 记录目录。
    ///
    /// 父会话取「init 记录 → 打开时的父会话断言」：两者不一致时按 init 记录返回，不伪造事实；
    /// 只有 init 缺失或不含父会话（旧子代理转录没有 init 的边界）时才用断言补位。
    fn restored_context(
        &self,
        session_id: &SessionId,
        init: &Option<InitInfo>,
        entry_cwd: Option<PathBuf>,
        metadata_cwd: Option<PathBuf>,
        cwd: Option<PathBuf>,
        parent_session_id: Option<&SessionId>,
    ) -> Result<SessionContext, SessionError> {
        // 创建时的工作目录取转录 init 记录（没有时取条目顶层记录）的目录。
        let recorded_cwd = init
            .as_ref()
            .map(|info| info.cwd.clone())
            .filter(|cwd| !cwd.as_os_str().is_empty())
            .or(entry_cwd);
        let workspace_id = init.as_ref().and_then(|info| info.workspace_id.clone());
        // 创建时的工作目录：转录记录 → 缺省回退 process.cwd()（AR-SE-10）。
        let original_cwd = match recorded_cwd {
            Some(recorded) => recorded,
            None => resolve_cwd(None)?,
        };
        let mut workspace = SessionDirectory {
            id: workspace_id,
            cwd: Some(original_cwd.clone()),
        };
        // 当前目录：覆写 > 最后一次 cwd 元数据事实 > 记录目录（旧转录没有事实）。
        if let Some(current) = cwd.or(metadata_cwd.clone()) {
            workspace.cwd = Some(current);
        }
        // 真实工作目录与当前目录同源：worktree 之后只改当前目录，这里保持不变。
        let session_cwd = workspace.cwd.clone().unwrap_or_default();
        // 数据目录按磁盘事实推导：`cd` 把握手与会话目录迁到新项目目录；没有事实的旧转录取
        // 记录目录。创建目录总由上面补全，项目目录因此总能推导（会话数据管理 §转录读写）。
        let data_cwd = metadata_cwd.unwrap_or_else(|| original_cwd.clone());
        let session_project_dir = self.inner.config.session_project_dir(&data_cwd);
        Ok(SessionContext {
            session_id: session_id.clone(),
            workspace,
            original_cwd,
            session_project_dir,
            session_cwd,
            parent_session_id: init
                .as_ref()
                .and_then(|info| info.parent_session_id.clone())
                .or_else(|| parent_session_id.cloned()),
        })
    }

    /// 变更当前工作目录：改 `workspace.cwd`、真实工作目录 `session_cwd` 与 `session_project_dir`
    /// （会话数据随 `cd` 迁到新工作目录的项目目录），创建时的工作目录不变；返回变更前的当前工作
    /// 目录。调用方（session-meta-cwd）在转录迁移成功后调用，`get_session_data_dir` 因此指向磁盘上
    /// 的实际位置。
    ///
    /// worktree 的临时切换走 `change_current_cwd`（只改当前工作目录，不动真实工作目录、创建目录与
    /// 数据目录）。
    /// 会话未登记返回 `Err(NotFound)`；变更前没有登记目录时按设计的缺省规则取
    /// process.cwd()（AR-SE-10）。
    pub(super) fn change_cwd(
        &self,
        session_id: &SessionId,
        target_dir: PathBuf,
    ) -> Result<PathBuf, SessionError> {
        // 旧目录在取写锁之前解析：缺省回退要做路径规范化（文件系统调用），不把这段等待带进临界区。
        let cwd = self.with_entry(session_id, |entry| entry.context.workspace.cwd.clone())?;
        let previous = effective_cwd(cwd.as_deref())?;
        let mut registry = self.write_registry()?;
        let entry = registry.get_mut(session_id).ok_or(SessionError::NotFound)?;
        entry.context.session_project_dir = self.inner.config.session_project_dir(&target_dir);
        entry.context.session_cwd = target_dir.clone();
        entry.context.workspace.cwd = Some(target_dir);
        Ok(previous)
    }

    /// 临时切换本会话的当前工作目录（运行时目录，worktree 进出走这里）：只改 `workspace.cwd`，真实
    /// 工作目录 `session_cwd`、创建目录 `original_cwd` 与数据目录 `session_project_dir` 都不动。转录
    /// 与文件历史没有迁移，仍从原项目目录读取。
    pub(crate) fn change_current_cwd(
        &self,
        session_id: &SessionId,
        target_dir: PathBuf,
    ) -> Result<PathBuf, SessionError> {
        let cwd = self
            .with_entry(session_id, |entry| {
                (!entry.disposed).then(|| entry.context.workspace.cwd.clone())
            })?
            .ok_or(SessionError::NotFound)?;
        let previous = effective_cwd(cwd.as_deref())?;
        let mut registry = self.write_registry()?;
        let entry = registry
            .get_mut(session_id)
            .filter(|entry| !entry.disposed)
            .ok_or(SessionError::NotFound)?;
        entry.context.workspace.cwd = Some(target_dir);
        Ok(previous)
    }

    /// 读取会话当前工作目录；会话未登记返回 `Err(NotFound)`。
    ///
    /// 登记目录缺席时按设计的缺省规则回退 process.cwd()（AR-SE-10）；`workspace` 标识不参与定位
    /// （会话数据管理 §session.get「契约保留，当前不参与定位」）。
    pub(super) fn get_cwd(&self, session_id: &SessionId) -> Result<PathBuf, SessionError> {
        let cwd = self.with_entry(session_id, |entry| entry.context.workspace.cwd.clone())?;
        effective_cwd(cwd.as_deref())
    }

    /// 读取会话的真实工作目录（`SessionContext::session_cwd`）；会话未登记返回 `Err(NotFound)`。
    ///
    /// 新建时取创建目录，恢复时取打开覆写、最后一次 `cd` 的目录或转录 init 记录的目录；运行期只有
    /// `change_cwd`（`cd`）改它，worktree 的临时切换只改 `workspace.cwd`。登记值为空时按缺省规则
    /// 回退当前工作目录、再回退 process.cwd()（AR-SE-10）。
    pub(super) fn get_session_cwd(&self, session_id: &SessionId) -> Result<PathBuf, SessionError> {
        let (real, cwd) = self.with_entry(session_id, |entry| {
            (
                entry.context.session_cwd.clone(),
                entry.context.workspace.cwd.clone(),
            )
        })?;
        if real.as_os_str().is_empty() {
            return effective_cwd(cwd.as_deref());
        }
        Ok(real)
    }

    /// 读取会话工作区：`id` 与 `cwd` 的当前值；会话未登记返回 `Err(NotFound)`。
    /// `NOTE(workspace-reserved)`：标识是契约保留字段，本方法只如实读出登记值，不按标识反查目录。
    pub(super) fn get_workspace(
        &self,
        session_id: &SessionId,
    ) -> Result<SessionDirectory, SessionError> {
        self.with_entry(session_id, |entry| entry.context.workspace.clone())
    }

    /// 读取会话工作区的标识；只按目录登记的会话返回 `Ok(None)`，会话未登记返回 `Err(NotFound)`。
    pub(super) fn get_workspace_id(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<WorkspaceId>, SessionError> {
        self.with_entry(session_id, |entry| entry.context.workspace.id.clone())
    }

    /// 读取会话创建时的工作目录（不可变，新建时取创建目录，恢复时取转录 init 条目的目录）；
    /// 会话未登记返回 `Err(NotFound)`。
    ///
    /// 登记值为空时按设计缺省规则回退当前工作目录、再回退 process.cwd()（AR-SE-10）。
    pub(super) fn get_create_cwd(&self, session_id: &SessionId) -> Result<PathBuf, SessionError> {
        let (created, cwd) = self.with_entry(session_id, |entry| {
            (
                entry.context.original_cwd.clone(),
                entry.context.workspace.cwd.clone(),
            )
        })?;
        if created.as_os_str().is_empty() {
            return effective_cwd(cwd.as_deref());
        }
        Ok(created)
    }

    /// 读取会话数据的存储目录 `{session_project_dir}/{session_id}`：`session_project_dir` 是会话
    /// 数据所在的项目目录，因此 `cd` 迁移转录后返回新位置，而 worktree 的临时切换（只改当前工作
    /// 目录）不改变它。只做路径运算，不创建也不校验目录。
    ///
    /// 返回绝对路径：配置根目录相对（环境变量或当前目录回退）时先取绝对形式，与其余
    /// `get_cwd` / `get_create_cwd` 直接返回登记值不同。
    ///
    /// 会话未登记返回 `Err(NotFound)`；登记的 `session_project_dir` 为空时按当前工作目录推导
    /// （会话数据管理 §「转录读写（按 sessionProjectDir 定位文件）」）。
    pub(super) fn session_data_dir(&self, session_id: &SessionId) -> Result<PathBuf, SessionError> {
        let (project_dir, cwd) = self.with_entry(session_id, |entry| {
            (
                entry.context.session_project_dir.clone(),
                entry.context.workspace.cwd.clone(),
            )
        })?;
        let project_dir = match project_dir.as_os_str().is_empty() {
            false => project_dir,
            true => self
                .inner
                .config
                .session_project_dir(&effective_cwd(cwd.as_deref())?),
        };
        let directory = project_dir.join(session_id.as_str());
        std::path::absolute(&directory).map_err(|error| {
            SessionError::Internal(format!("session data dir unavailable: {error}"))
        })
    }

    /// 会话是否禁用持久化（`disable_persistence`）：禁用的会话不写转录，`cd` 据此区分
    /// "没有转录可迁移"与"转录后端不可用"；会话未登记返回 `Err(NotFound)`。
    pub(super) fn is_persistence_disabled(
        &self,
        session_id: &SessionId,
    ) -> Result<bool, SessionError> {
        self.with_entry(session_id, |entry| entry.disable_persistence)
    }

    /// 关闭会话（D9）：未登记时返回 `Err(NotFound)`；否则走 dispose 链，`disposed` 取它的结果，
    /// 会话已在销毁流程中时为 `false`，不重复销毁。注册表锁中毒时同样按未登记处理。
    pub(super) async fn close(&self, session_id: &SessionId) -> Result<CloseReport, SessionError> {
        self.close_with_reason(session_id, SessionCloseReason::UserRequest)
            .await
    }

    /// 按给定原因关闭会话；dispose 链把原因随 `session-management/session/next/closed` 发给订阅方。
    ///
    /// 关闭连带它的全部已登记下级会话：先更深的下级、再直接下级，最后是本会话（顺序由
    /// [`Session::close_order`] 给出）。下级沿用本次调用的原因，不另造「父会话关闭」这类原因；
    /// 下级的收尾失败（并发关闭已经把它撤掉）不阻断本次关闭，调用方点名会话的结果才是本次调用的
    /// 结果。会话未登记时返回 `Err(NotFound)`，与变更前一致。
    pub(super) async fn close_with_reason(
        &self,
        session_id: &SessionId,
        reason: SessionCloseReason,
    ) -> Result<CloseReport, SessionError> {
        self.ensure_exists(session_id).await?;
        let descendants = self.close_order(session_id)?;
        let disposed = self.dispose_in_order(descendants, session_id, reason).await;
        Ok(CloseReport {
            hooks_elapsed: None,
            mcp_disconnect_failures: Vec::new(),
            skipped_resources: Vec::new(),
            disposed,
        })
    }

    /// 重置会话消息（D3，固定保留身份）。写锁纪律同消息写入：
    ///
    /// 1. 读注册表，取会话写锁；未登记，或已进入销毁流程（不等锁）→ `SessionNotFound`；
    /// 2. 等写锁，重新查表：已进入销毁流程 → `SessionNotFound`；
    /// 3. 持久化一条回退边界，锚在 init 条目上（没有 init 时无锚、开启新链）；禁用持久化时跳过，
    ///    失败 → `Write(..)`，视图不变；
    /// 4. 清空视图，修订 +1，返回会话信息。
    ///
    /// Delete a session: close it, delete its metadata, then delete its transcript.
    /// A missing session is `NotFound`.
    ///
    /// The order matters: closing stops in-flight writes first, metadata goes next, the
    /// transcript last. A failed step aborts the rest. Missing metadata or transcript is not
    /// an error, so a partly failed delete can be retried.
    ///
    /// 未登记的会话（例如服务重启后尚未加载）没有进行中的写入，不需要关闭，直接删除元数据
    /// 与转录。
    ///
    /// 关闭走 [`Self::close`]，因此挂在它下面的已登记子会话一并关闭；转录删除同时清掉会话数据
    /// 目录（`get_session_data_dir` 指向的目录），会话没有主转录文件时同样清目录。
    ///
    /// 删除成功后发布 `session-management/session/next/deleted`。它是通知型事件：只在删除已生效后发出，删除返回前
    /// 等待全部订阅方执行完成，某个订阅方失败不影响删除结果。载荷带上删除前的父子关系：记录随会话
    /// 一起消失，订阅方只能从这里拿到它。
    pub(crate) async fn delete(&self, session_id: &SessionId) -> Result<(), SessionError> {
        self.ensure_exists(session_id).await?;
        let response = self.get_session(session_id).await?;
        // 注册表里的条目比查询投影更完整（投影只把「转录落在父会话目录」证明出的形态记成
        // `Parent`）；条目在随后的 `close` 里被移除，先把事实取走。
        let registered = self.read_registry().ok().and_then(|registry| {
            registry
                .get(session_id)
                .map(|entry| (entry.context.parent_session_id.clone(), entry.parent_type))
        });
        let (parent_session_id, parent_type) = registered
            .unwrap_or_else(|| (response.info.parent_id.clone(), response.info.parent_type));
        let generation = self
            .read_registry()?
            .get(session_id)
            .map(|entry| entry.generation);
        if self.read_registry()?.get(session_id).is_some() {
            self.close(session_id).await?;
        }
        self.inner
            .meta
            .api
            .delete_session_meta(session_id)
            .await
            .map_err(|error| SessionError::Internal(format!("{error:?}")))?;
        // 从未落盘的会话也要丢掉待落盘登记：删除之后同 ID 的写入不能凭空把它复活。
        self.inner.pending.forget(session_id);
        self.inner
            .transcript
            .api
            .delete_transcript(session_id, true)
            .await
            .map_err(SessionError::Transcript)?;
        self.remove_swap_dir(session_id);
        self.inner
            .events
            .deleted(
                session_id,
                SessionDeletedPayload {
                    parent_session_id,
                    parent_type,
                },
            )
            .await;
        // 删除事件先交给现有作用域，之后只退役这一次会话，不能影响同 ID 的新代次。
        if let Some(generation) = generation {
            self.inner
                .events
                .release_scope(session_id.as_str(), generation);
        }
        Ok(())
    }

    pub(super) async fn reset_messages(
        &self,
        session_id: &SessionId,
    ) -> Result<SessionInfo, ResetMessagesError> {
        self.ensure_open(session_id)
            .await
            .map_err(|error| ResetMessagesError(map_session_write_error(error)))?;
        // 1 取写锁与持久化开关；未登记或已进入销毁流程的会话不等锁，立即拒绝。
        let (write_lock, disable_persistence) = self
            .read_entry(session_id, lock_target)
            .map_err(ResetMessagesError)?
            .map_err(ResetMessagesError)?;
        // 2 等写锁后重新查表。
        let _serialized = write_lock.lock().await;
        let (created_at_ms, directory, parent_id) = self
            .read_entry(session_id, |entry| {
                let entry = live_entry(entry, &write_lock)?;
                Ok((
                    entry.created_at_ms,
                    entry.workspace_cwd().to_path_buf(),
                    entry.context.parent_session_id.clone(),
                ))
            })
            .map_err(ResetMessagesError)?
            .map_err(ResetMessagesError)?;
        // 3 `updated` 与清空操作的写入戳出自同一次时钟读数。
        let (updated_at_ms, now) = self.now();
        let clear = op_entry(
            OperationKind::Rewind,
            None,
            None,
            None,
            Vec::new(),
            &directory,
            &now,
        );
        self.persist(session_id, vec![clear], disable_persistence)
            .await
            .map_err(|failure| ResetMessagesError(failure.error))?;
        // 4
        self.update_locked_entry(session_id, &write_lock, |entry| {
            let result = entry.log.apply(Op::Rewind { keep: 0 });
            if result.is_ok() {
                entry.summary = None;
            }
            result
        })
        .map_err(ResetMessagesError)?
        .map_err(|error| ResetMessagesError(MessageWriteError::Internal(error.to_string())))?;
        Ok(SessionInfo {
            id: session_id.clone(),
            directory,
            project_id: "default".into(),
            version: Some(APP_VERSION.to_owned()),
            time: SessionTime {
                created: Some(created_at_ms),
                updated: Some(updated_at_ms),
                archived: None,
            },
            parent_id,
            // 重置不改父子关系：形态沿用登记项记录的形态（未记录时省略）。
            parent_type: None,
        })
    }
}

impl Session {
    /// 冷启动流式重放：单次流式读取 batch，边重放边投影消息到分页存储并统计摘要；不保留整份记录列表。
    async fn restore_streaming(
        &self,
        session_id: &SessionId,
        parent_session_id: Option<&SessionId>,
        swap_dir: PathBuf,
        swap_ram_budget: usize,
    ) -> Result<Restored, SessionError> {
        let target = match parent_session_id {
            Some(parent) => TranscriptTarget::SubSession {
                session_id: session_id.clone(),
                parent_session_id: parent.clone(),
            },
            None => TranscriptTarget::Session(session_id.clone()),
        };
        let params = ReadStreamParams {
            select: None,
            key_values: None,
            range: Default::default(),
            limit: None,
            direction: ReadDirection::Forward,
            skip_file_history_snapshots: false,
        };
        let mut stream =
            self.inner
                .transcript
                .api
                .read_events_stream(&target, params, ReadChunk::Batch(256));
        let store = Arc::new(MessageStore::new(swap_dir.clone(), swap_ram_budget));
        let mut replay_log = ViewLog::with_store(Arc::clone(&store));
        let mut init: Option<InitInfo> = None;
        let mut entry_cwd: Option<PathBuf> = None;
        let mut metadata_cwd: Option<PathBuf> = None;
        let mut dropped_unreadable = 0_u32;
        let mut first_created_at: Option<u64> = None;
        let mut first_timestamp: Option<u64> = None;
        let mut init_timestamp: Option<u64> = None;
        let mut message_count = 0_u64;
        let mut first_summary_timestamp: Option<u64> = None;
        let mut last_summary_timestamp: Option<u64> = None;
        let mut saw_record = false;
        let mut pinned_slots: Vec<SlotId> = Vec::new();
        let mut trailing_metadata_slots: Vec<SlotId> = Vec::new();
        let mut empty_id_slots: Vec<SlotId> = Vec::new();
        let mut content_message_index: usize = 0;
        let mut had_transcript_op = false;
        let mut empty_trailing_or_pinned = false;

        while let Some(item) = stream.next().await {
            let batch = match item {
                Ok(batch) => batch,
                Err(TranscriptError::BackendError { .. }) if !saw_record => {
                    // branch 形态的转录不支持流式读取：回退到 read_events 基线拼接路径。
                    drop(stream);
                    let records = self.read_history(session_id, parent_session_id).await?;
                    return restore(session_id, records, swap_dir, swap_ram_budget);
                }
                Err(TranscriptError::BackendUnavailable { .. }) => {
                    return Err(SessionError::NotFound);
                }
                Err(error) => return Err(map_session_error(error)),
            };
            for record in batch {
                let entry = record.entry;
                if entry.get("type").and_then(Value::as_str) == Some("format") {
                    continue;
                }
                saw_record = true;
                if first_created_at.is_none() {
                    first_created_at = Some(record.created_at);
                    first_timestamp = timestamp_ms(&entry);
                }
                message_count = message_count.saturating_add(
                    crate::codeagent::transcript_jsonl::lite::message_count(&entry),
                );
                if let Some(ts) =
                    crate::codeagent::transcript_jsonl::format::entry_timestamp_millis(&entry)
                {
                    first_summary_timestamp.get_or_insert(ts);
                    last_summary_timestamp = Some(ts);
                }
                if entry_cwd.is_none() {
                    entry_cwd = entry
                        .get("cwd")
                        .and_then(Value::as_str)
                        .filter(|cwd| !cwd.is_empty())
                        .map(PathBuf::from);
                }
                if entry.get("type").and_then(Value::as_str) == Some("system") {
                    match cwd_meta_change(&entry) {
                        CwdMetaChange::Set(directory) => metadata_cwd = Some(directory),
                        CwdMetaChange::Cleared => metadata_cwd = None,
                        CwdMetaChange::NotCwd => {}
                    }
                    if init_timestamp.is_none() && looks_like_init(&entry) {
                        init_timestamp = timestamp_ms(&entry);
                    }
                }
                let has_message_body = entry.get("message").is_some();
                let pinned = is_pinned(&entry);
                let kind = crate::codeagent::transcript_jsonl::format::record_kind(&entry);
                if pinned {
                    match project_owned(entry) {
                        Projected::Init(info) => {
                            if init.is_none() {
                                init = Some(info);
                            }
                        }
                        Projected::Message(message) => {
                            let slot = u32::try_from(store.slot_count())
                                .map_err(|_| SessionError::Internal("slot id overflow".into()))?;
                            if message.head().id.0.is_empty() {
                                empty_id_slots.push(slot);
                                empty_trailing_or_pinned = true;
                            }
                            store
                                .insert(&message, SlotKind::Transcript)
                                .map_err(store_session_error)?;
                            pinned_slots.push(slot);
                        }
                        Projected::Other => {
                            if has_message_body {
                                dropped_unreadable += 1;
                            }
                        }
                    }
                    continue;
                }
                match kind {
                    Some(crate::codeagent::transcript_jsonl::format::RecordKind::Branch) => {}
                    Some(crate::codeagent::transcript_jsonl::format::RecordKind::Message) => {
                        match project_owned(entry) {
                            Projected::Init(info) => {
                                if init.is_none() {
                                    init = Some(info);
                                }
                            }
                            Projected::Message(mut message) => {
                                content_message_index = content_message_index.saturating_add(1);
                                if message.head().id.0.is_empty() {
                                    let slot = u32::try_from(store.slot_count()).map_err(|_| {
                                        SessionError::Internal("slot id overflow".into())
                                    })?;
                                    empty_id_slots.push(slot);
                                    message.head_mut().id =
                                        legacy_message_id(session_id, content_message_index);
                                }
                                replay_log
                                    .replay_append(message)
                                    .map_err(store_session_error)?;
                            }
                            Projected::Other => {
                                if has_message_body {
                                    dropped_unreadable += 1;
                                }
                            }
                        }
                    }
                    Some(crate::codeagent::transcript_jsonl::format::RecordKind::Metadata) => {
                        if let Some(spec) = legacy_boundary_op(&entry) {
                            had_transcript_op = true;
                            let keep = match spec.anchor.as_deref() {
                                None => 0,
                                Some(anchor) => match replay_log
                                    .uuid_position(anchor)
                                    .map_err(store_session_error)?
                                {
                                    Some(position) => position + 1,
                                    None => continue,
                                },
                            };
                            replay_log
                                .apply(Op::Rewind { keep })
                                .map_err(store_session_error)?;
                            match project_owned(entry) {
                                Projected::Init(info) => {
                                    if init.is_none() {
                                        init = Some(info);
                                    }
                                }
                                Projected::Message(message) => {
                                    replay_log
                                        .replay_append(message)
                                        .map_err(store_session_error)?;
                                }
                                Projected::Other => {
                                    if has_message_body {
                                        dropped_unreadable += 1;
                                    }
                                }
                            }
                        } else {
                            match project_owned(entry) {
                                Projected::Init(info) => {
                                    if init.is_none() {
                                        init = Some(info);
                                    }
                                }
                                Projected::Message(message) => {
                                    let slot = u32::try_from(store.slot_count()).map_err(|_| {
                                        SessionError::Internal("slot id overflow".into())
                                    })?;
                                    if message.head().id.0.is_empty() {
                                        empty_id_slots.push(slot);
                                        empty_trailing_or_pinned = true;
                                    }
                                    store
                                        .insert(&message, SlotKind::Inline)
                                        .map_err(store_session_error)?;
                                    trailing_metadata_slots.push(slot);
                                }
                                Projected::Other => {
                                    if has_message_body {
                                        dropped_unreadable += 1;
                                    }
                                }
                            }
                        }
                    }
                    Some(crate::codeagent::transcript_jsonl::format::RecordKind::Op) => {
                        had_transcript_op = true;
                        if let Some(spec) = parse_op(&entry) {
                            // 与旧 replay::materialize 一致：非法内联条目（缺 uuid、
                            // 非消息类型、缺 message 载荷）丢弃，不影响其余合法条目。
                            let messages = spec
                                .with
                                .iter()
                                .filter_map(|value| inline_record(value, 0).ok())
                                .filter_map(|record| match project_owned(record.entry) {
                                    Projected::Message(message) => Some(message),
                                    _ => None,
                                })
                                .collect();
                            apply_transcript_op(&mut replay_log, &spec, messages)
                                .map_err(store_session_error)?;
                        }
                    }
                    None => {}
                }
            }
        }
        drop(stream);
        if !saw_record {
            return Err(SessionError::NotFound);
        }
        let mut pinned_slots = pinned_slots;
        let mut trailing_metadata_slots = trailing_metadata_slots;
        // 老转录空 id 的消息：无 op 的常见路径已在流式投影时按最终顺序补号；只有发生
        // transcript op（可能改变最终顺序）或存在 pinned/trailing 空 id 消息时才做一次 O(n) 校正。
        if !empty_id_slots.is_empty() && (had_transcript_op || empty_trailing_or_pinned) {
            let empty_set: HashSet<SlotId> = empty_id_slots.into_iter().collect();
            let mut position: usize = 0;
            let mut pinned_index = 0usize;
            while pinned_index < pinned_slots.len() {
                let slot = pinned_slots[pinned_index];
                position += 1;
                if empty_set.contains(&slot) {
                    let mut message = store.load(slot).map_err(store_session_error)?;
                    message.head_mut().id = legacy_message_id(session_id, position);
                    let replacement = store
                        .insert(&message, SlotKind::Transcript)
                        .map_err(store_session_error)?;
                    pinned_slots[pinned_index] = replacement;
                }
                pinned_index += 1;
            }
            let view_len = replay_log.len();
            for index in 0..view_len {
                let slot = replay_log.view_slots()[index];
                position += 1;
                if empty_set.contains(&slot) {
                    let mut message = store.load(slot).map_err(store_session_error)?;
                    message.head_mut().id = legacy_message_id(session_id, position);
                    let replacement = store
                        .insert(&message, SlotKind::Transcript)
                        .map_err(store_session_error)?;
                    replay_log
                        .replace_replay_slot_at(index, replacement)
                        .map_err(store_session_error)?;
                }
            }
            for slot in trailing_metadata_slots.iter_mut() {
                position += 1;
                if empty_set.contains(slot) {
                    let mut message = store.load(*slot).map_err(store_session_error)?;
                    message.head_mut().id = legacy_message_id(session_id, position);
                    let replacement = store
                        .insert(&message, SlotKind::Transcript)
                        .map_err(store_session_error)?;
                    *slot = replacement;
                }
            }
        }
        let log = replay_log.finish_restored(pinned_slots, trailing_metadata_slots);
        let created_at_ms = init_timestamp
            .or_else(|| first_created_at.filter(|value| *value > 0))
            .or(first_timestamp)
            .unwrap_or(0);
        let summary = self
            .stream_summary(
                session_id,
                message_count,
                first_summary_timestamp,
                last_summary_timestamp,
            )
            .await;
        Ok(Restored {
            init,
            entry_cwd,
            metadata_cwd,
            log,
            dropped_unreadable,
            created_at_ms,
            summary,
        })
    }

    async fn stream_summary(
        &self,
        session_id: &SessionId,
        message_count: u64,
        first_timestamp: Option<u64>,
        last_timestamp: Option<u64>,
    ) -> Option<TranscriptSummary> {
        let path = self
            .inner
            .transcript
            .api
            .get_transcript_path(session_id)
            .await
            .ok()
            .flatten()?;
        let metadata = std::fs::metadata(&path).ok();
        let file_size = metadata.as_ref().map(|meta| meta.len()).unwrap_or(0);
        let mtime = metadata
            .as_ref()
            .and_then(|meta| meta.modified().ok())
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0);
        let first_prompt = crate::codeagent::transcript_jsonl::lite::head_prompt_for_path(&path);
        Some(TranscriptSummary {
            session_id: session_id.clone(),
            file_size,
            message_count,
            first_prompt,
            created_at: first_timestamp.unwrap_or(mtime),
            updated_at: last_timestamp.unwrap_or(mtime),
        })
    }
}

fn store_session_error(error: MessageStoreError) -> SessionError {
    SessionError::Internal(error.to_string())
}

fn is_pinned(entry: &Value) -> bool {
    entry.get("type").and_then(Value::as_str) == Some("system")
        && entry.get("subtype").and_then(Value::as_str) == Some("init")
}

fn apply_transcript_op(
    log: &mut ViewLog,
    spec: &OpSpec,
    messages: Vec<Message>,
) -> Result<(), MessageStoreError> {
    match spec.kind {
        OpKind::Insert => {
            let mut seen = HashSet::new();
            for message in &messages {
                let uuid = message.head().uuid.clone();
                if log.uuid_position(&uuid)?.is_some() || !seen.insert(uuid) {
                    // 与旧 replay 一致：重复 uuid 的插入操作整体忽略。
                    return Ok(());
                }
            }
            let at = match spec.anchor.as_deref() {
                None => log.len(),
                Some(anchor) => match log.uuid_position(anchor)? {
                    Some(position) => position,
                    None => return Ok(()),
                },
            };
            log.apply(Op::Insert { at, messages })?;
        }
        OpKind::Delete => {
            let Some((start, end)) = locate_uuid_range(log, spec)? else {
                return Ok(());
            };
            log.apply(Op::Delete { start, end })?;
        }
        OpKind::Replace => {
            let Some((start, end)) = locate_uuid_range(log, spec)? else {
                return Ok(());
            };
            log.apply(Op::Replace {
                start,
                end,
                with: messages,
            })?;
        }
        OpKind::Rewind => {
            let keep = match spec.anchor.as_deref() {
                None => 0,
                Some(anchor) => match log.uuid_position(anchor)? {
                    Some(position) => position,
                    None => return Ok(()),
                },
            };
            log.apply(Op::Rewind { keep })?;
        }
        OpKind::Compact => {
            if spec.to.is_none() {
                let at = log.len();
                log.apply(Op::Insert { at, messages })?;
            } else {
                let Some((start, end)) = locate_uuid_range(log, spec)? else {
                    return Ok(());
                };
                log.apply(Op::Replace {
                    start,
                    end,
                    with: messages,
                })?;
            }
        }
    }
    Ok(())
}

fn locate_uuid_range(
    log: &ViewLog,
    spec: &OpSpec,
) -> Result<Option<(usize, usize)>, MessageStoreError> {
    let Some(from) = spec.from.as_deref() else {
        return Ok(None);
    };
    let Some(to) = spec.to.as_deref() else {
        return Ok(None);
    };
    let Some(start) = log.uuid_position(from)? else {
        return Ok(None);
    };
    let Some(end) = log.uuid_position(to)? else {
        return Ok(None);
    };
    Ok((start <= end).then_some((start, end)))
}

/// 恢复出的会话状态：身份、工作目录、消息日志与创建时刻，由一次遍历同时得到。
struct Restored {
    /// 首个 init 条目记录的会话身份。
    init: Option<InitInfo>,
    /// 首条带非空顶层 `cwd` 的条目记录的工作目录。
    entry_cwd: Option<PathBuf>,
    /// 转录里最后一次 cwd 元数据事实给出的当前工作目录；`cd` 之后就是新目录。
    metadata_cwd: Option<PathBuf>,
    /// 按文件顺序恢复出的消息日志。
    log: ViewLog,
    /// 带消息体却读不出消息、被丢弃的条目数。
    dropped_unreadable: u32,
    /// 转录记录的会话创建时刻（见原 `restored_created_at` 的优先级）。
    created_at_ms: u64,
    /// 恢复期顺带算出的转录摘要缓存；分支回退等无法流式统计时为 `None`。
    summary: Option<TranscriptSummary>,
}

/// 一条记录是否会被 [`Projected::Init`] 识别（供取创建时刻用，不消耗记录）。
fn looks_like_init(entry: &Value) -> bool {
    entry.get("type").and_then(Value::as_str) == Some("system")
        && (entry.get("subtype").and_then(Value::as_str) == Some("init") || is_legacy_init(entry))
}

/// 按修订顺序消费转录条目，一次遍历得到恢复所需的全部状态：
/// 首个 `Init` 给出会话身份，`Message` 投影后按序进消息日志（空 `id` 按会话 ID 与记录位置补号），
/// `Other` 跳过；`cwd` 元数据事实按序覆盖；创建时刻按 init 时间戳 → 首条 created_at → 首条时间戳取。
fn restore(
    session_id: &SessionId,
    records: Vec<EntryRecord>,
    swap_dir: PathBuf,
    swap_ram_budget: usize,
) -> Result<Restored, SessionError> {
    let mut init: Option<InitInfo> = None;
    let mut entry_cwd: Option<PathBuf> = None;
    let mut metadata_cwd: Option<PathBuf> = None;
    let mut log = ViewLog::new(swap_dir, swap_ram_budget);
    let mut dropped_unreadable = 0_u32;
    let mut message_index = 0_usize;
    let mut first_created_at: Option<u64> = None;
    let mut first_timestamp: Option<u64> = None;
    let mut init_timestamp: Option<u64> = None;

    for record in records {
        let entry = record.entry;
        if first_created_at.is_none() {
            first_created_at = Some(record.created_at);
            first_timestamp = timestamp_ms(&entry);
        }
        if entry_cwd.is_none() {
            entry_cwd = entry
                .get("cwd")
                .and_then(Value::as_str)
                .filter(|cwd| !cwd.is_empty())
                .map(PathBuf::from);
        }
        // cwd 元数据事实与 init 都是 `type=system` 条目：其他类型不必做这些查找。
        if entry.get("type").and_then(Value::as_str) == Some("system") {
            // cwd 元数据事实按修订顺序覆盖：最后一条决定当前目录，删除则回到记录目录。
            match cwd_meta_change(&entry) {
                CwdMetaChange::Set(directory) => metadata_cwd = Some(directory),
                CwdMetaChange::Cleared => metadata_cwd = None,
                CwdMetaChange::NotCwd => {}
            }
            if init_timestamp.is_none() && looks_like_init(&entry) {
                init_timestamp = timestamp_ms(&entry);
            }
        }
        let has_message_body = entry.get("message").is_some();
        match project_owned(entry) {
            Projected::Init(info) => {
                if init.is_none() {
                    init = Some(info);
                }
            }
            Projected::Message(mut message) => {
                message_index += 1;
                if message.head().id.0.is_empty() {
                    message.head_mut().id = legacy_message_id(session_id, message_index);
                }
                log.apply(Op::Append(vec![message]))
                    .map_err(|error| SessionError::Internal(error.to_string()))?;
            }
            Projected::Other => {
                if has_message_body {
                    dropped_unreadable += 1;
                }
            }
        }
    }
    let created_at_ms = init_timestamp
        .or_else(|| first_created_at.filter(|value| *value > 0))
        .or(first_timestamp)
        .unwrap_or(0);
    Ok(Restored {
        init,
        entry_cwd,
        metadata_cwd,
        log,
        dropped_unreadable,
        created_at_ms,
        summary: None,
    })
}

/// 按记录逐条重放成消息日志：消息记录追加一条消息，init 与其他记录不产生消息、也不占修订。
///
/// 恢复与不落盘分叉共用这份重放规则：它决定「哪些条目算会话内容」。返回日志与带消息体却读不出
/// 消息的条目数（被丢弃的会话内容），由调用方决定如何汇总记录。
pub(super) fn replay_records<'a>(
    records: impl IntoIterator<Item = &'a EntryRecord>,
    session_id: &SessionId,
    swap_dir: PathBuf,
    swap_ram_budget: usize,
) -> Result<(ViewLog, u32), MessageStoreError> {
    let mut log = ViewLog::new(swap_dir, swap_ram_budget);
    let mut message_index = 0;
    let mut dropped_unreadable = 0_u32;
    for record in records {
        match project(&record.entry) {
            Projected::Message(mut message) => {
                message_index += 1;
                if message.head().id.0.is_empty() {
                    message.head_mut().id = legacy_message_id(session_id, message_index);
                }
                log.apply(Op::Append(vec![message]))?;
            }
            // init 条目不属于消息日志的修订序列：实时写入只为消息操作分配修订，恢复时若
            // 替它占号，同一数字重开前后会指向不同快照。
            Projected::Init(_) => {}
            // 其余条目不进入消息日志。其中带消息体却读不出消息的条目（例如未知角色）
            // 是被丢弃的会话内容：只计数，调用方汇总记一条。
            Projected::Other => {
                if record.entry.get("message").is_some() {
                    dropped_unreadable += 1;
                }
            }
        }
    }
    Ok((log, dropped_unreadable))
}

pub(super) fn next_generation() -> u64 {
    NEXT_GENERATION.fetch_add(1, Ordering::Relaxed)
}

/// 条目顶层 `timestamp`（ISO 8601）换算成 epoch 毫秒；缺失或无法解析时 `None`。
fn timestamp_ms(entry: &Value) -> Option<u64> {
    entry
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
        .and_then(|time| u64::try_from(time.timestamp_millis()).ok())
        .filter(|ms| *ms > 0)
}

/// 会话 ID 已登记时的错误。
fn already_registered() -> SessionError {
    SessionError::InvalidInput("session already registered".into())
}

/// 解析创建时的工作目录：`Some(p)` 必须是已存在的目录；`None` 取当前目录。
///
/// 入参来自客户端，不同平台、不同客户端的写法都可能不同，不能原样存进注册表与 init 条目：
///
/// 1. `~`、`~/…`（Windows 的 `~\…`）按当前用户主目录展开——主目录由标准库按平台取
///    `HOME` / `USERPROFILE`，客户端与服务端主目录写法不同也能落到同一处；`~user` 等其余写法
///    不是本机约定，原样保留；
/// 2. 相对路径按服务进程的当前目录展开；`C:foo` 这类盘符相对写法依赖进程的逐盘当前目录，
///    按非法输入拒绝；
/// 3. [`Path::canonicalize`] 解析符号链接与 `..`，得到真实绝对路径，同时证明目录确实存在；
/// 4. `canonicalize` 对文件同样成功，所以再确认解析结果是目录；
/// 5. Windows 的规范路径带 verbatim 前缀（`\\?\C:\…`、`\\?\UNC\…`），按
///    [`simplify_verbatim`] 去掉，得到下游（`cmd`、项目目录名、跨项目恢复命令）能直接使用的
///    普通写法；其他平台没有前缀，这一步是空操作。
///
/// 与 `workspace-management` 登记 workspace 根目录时的规范化是同一套规则，会话目录因此能与
/// 按目录查到的 workspace 直接比较。
fn resolve_cwd(cwd: Option<PathBuf>) -> Result<PathBuf, SessionError> {
    let requested = match cwd {
        Some(directory) if directory.as_os_str().is_empty() => {
            return Err(SessionError::InvalidInput("cwd must not be empty".into()));
        }
        Some(directory) => expand_home(directory, std::env::home_dir().as_deref())?,
        None => current_directory()?,
    };
    resolved_directory(&requested)
}

/// 解析成真实绝对路径，并确认它是目录。
fn resolved_directory(requested: &Path) -> Result<PathBuf, SessionError> {
    let absolute = absolute_path(requested)?;
    let canonical = absolute.canonicalize().map_err(|_| {
        SessionError::InvalidInput(format!(
            "cwd is not an existing directory: {}",
            requested.display()
        ))
    })?;
    if !canonical.is_dir() {
        return Err(SessionError::InvalidInput(format!(
            "cwd is not a directory: {}",
            requested.display()
        )));
    }
    Ok(simplify_verbatim(&canonical))
}

/// 展开成绝对路径：绝对路径原样返回，相对路径接到进程当前目录后面。盘符相对写法（`C:foo`）
/// 依赖进程的逐盘当前目录，无法解释成稳定的绝对路径，按非法输入拒绝。
fn absolute_path(requested: &Path) -> Result<PathBuf, SessionError> {
    if requested.is_absolute() {
        return Ok(requested.to_path_buf());
    }
    if matches!(requested.components().next(), Some(Component::Prefix(_))) {
        return Err(SessionError::InvalidInput(format!(
            "cwd is not an absolute directory: {}",
            requested.display()
        )));
    }
    Ok(current_directory()?.join(requested))
}

/// 进程当前目录。
fn current_directory() -> Result<PathBuf, SessionError> {
    std::env::current_dir()
        .map_err(|error| SessionError::Internal(format!("current directory unavailable: {error}")))
}

/// 把 `~`、`~/…`（Windows 的 `~\…`）展开成给定的主目录；`~user`、8.3 短名（`PROGRA~1`）等
/// 其他写法不是本机的主目录约定，原样返回。
fn expand_home(path: PathBuf, home: Option<&Path>) -> Result<PathBuf, SessionError> {
    let Ok(rest) = path.strip_prefix("~") else {
        return Ok(path);
    };
    let home = home.filter(|home| home.is_absolute()).ok_or_else(|| {
        SessionError::InvalidInput(
            "cwd starts with ~ but the user home directory is unavailable".into(),
        )
    })?;
    Ok(home.join(rest))
}

/// 新建会话的已解析参数（校验、销毁旧会话、解析 cwd 之后）。
struct NewSession {
    context: SessionContext,
    log: ViewLog,
    generation: u64,
    created_at_ms: u64,
    permission_mode: PermissionMode,
    disable_persistence: bool,
    parent_type: ParentType,
}

impl NewSession {
    fn into_entry(self) -> SessionEntry {
        SessionEntry {
            context: self.context,
            log: self.log,
            summary: None,
            generation: self.generation,
            created_at_ms: self.created_at_ms,
            permission_mode: self.permission_mode,
            disable_persistence: self.disable_persistence,
            parent_type: Some(self.parent_type),
            disposed: false,
            write_lock: Arc::default(),
        }
    }
}

/// 会话的有效工作目录：登记的目录优先，缺席时回退 process.cwd()。
///
/// 依据：`详细设计-内核-上下文-会话管理.md` AR-SE-10「cwd 缺省回退 process.cwd()」与
/// `directory/cd/design.md` §4「不注入会让服务端回退 process.cwd()」。`workspace` 是契约保留标识，
/// 不参与目录定位（`系统设计-内核-上下文-会话-会话数据管理.md` §session.get）。
fn effective_cwd(registered: Option<&Path>) -> Result<PathBuf, SessionError> {
    match registered {
        Some(cwd) => Ok(cwd.to_path_buf()),
        None => resolve_cwd(None),
    }
}

/// 新建会话的原始入参（校验与解析之前）。
struct CreateParts {
    session_id: Option<SessionId>,
    cwd: Option<PathBuf>,
    workspace_id: Option<WorkspaceId>,
    parent_session_id: Option<SessionId>,
    /// 由 `parent_session_id` 派生：带父会话即子代理会话，否则是根会话。
    parent_type: ParentType,
    permission_mode: Option<PermissionMode>,
    dispose_session_id: Option<SessionId>,
    disable_persistence: bool,
}

impl From<CreateSessionParams> for CreateParts {
    fn from(params: CreateSessionParams) -> Self {
        // `agent` / `model` / `permission` / `set_current_as_parent` 接受但无效：没有可承接的
        // 全局默认与环境当前会话（D11），因此不透传。
        let CreateSessionParams {
            session_id,
            cwd,
            workspace_id,
            parent_session_id,
            permission_mode,
            dispose_session_id,
            disable_persistence,
            ..
        } = params;
        Self {
            session_id,
            cwd,
            workspace_id,
            parent_type: if parent_session_id.is_some() {
                ParentType::Parent
            } else {
                ParentType::Root
            },
            parent_session_id,
            permission_mode,
            dispose_session_id,
            disable_persistence,
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session/lifecycle/tests.rs"]
mod tests;
