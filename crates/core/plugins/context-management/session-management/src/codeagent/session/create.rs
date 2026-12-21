//! 会话创建与恢复登记：创建参数校验、初始化上下文、注册表登记与初始条目物化。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use context_management_contracts::context::context_token_meter::PermissionMode;
use context_management_contracts::session::session::{
    CreateSessionParams, SessionCloseReason, SessionCreatedPayload, SessionDirectory,
};
use context_management_contracts::session::session_meta::SessionMetaLifecycle;
use context_management_contracts::session::{
    ParentType, SessionContext, SessionError, SessionHandle,
};
use context_management_contracts::transcript::EntryInput;
use core_contracts::{SessionId, WorkspaceId};
use serde_json::Value;

use super::codec::{init_entry, permission_mode_name};
use super::ids::generate_session_id;
use super::lifecycle::{already_registered, next_generation, resolve_cwd};
use super::registry::{SessionEntry, scope_cwd, workspace_cwd};
use super::session::Session;
use super::view_log::ViewLog;

/// 创建/恢复期间已打开元数据门闩；成功时解除，失败/取消时同步撤销本次代次。
pub(super) struct CreationGateGuard<'a> {
    lifecycle: &'a dyn SessionMetaLifecycle,
    session_id: SessionId,
    pub(super) armed: bool,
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
    pub(super) fn build_init(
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
    pub(super) fn creation_gate<'a>(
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
}
