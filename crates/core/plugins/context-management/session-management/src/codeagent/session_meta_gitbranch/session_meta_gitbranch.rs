//! `session-meta-gitbranch` 的核心：把会话工作目录里的当前 git 分支写成会话元数据。
//!
//! 分支不是会话头的字段，一律经 `SessionMetaService` 写入：事实是转录里的 `MetadataChanged`
//! 事件，`session/updated` 由 session-meta 在耐久提交后统一发布一次，本插件不重复推送。
//!
//! - 唯一归属：键固定为 `(session-meta-gitbranch, git_branch)`。值有三种状态，与会话契约的
//!   `gitBranch` 一致：分支名字符串、"已探测但没有分支"（JSON `null`，目录不是 git 仓库或处于
//!   游离 HEAD）、以及键缺席（尚未探测）。
//! - 探测来源：`codeagent.git` 的 `resolve_repo`。git 服务缺席或探测失败时**不写**——把
//!   "探测不到"写成 `null` 会让调用方把"不确定"当成"确定没有分支"。
//! - 触发时机：会话创建（`session-meta/create`）、会话恢复（`session/state-restored`）、
//!   工作目录切换的同步刷新（`session/cwd_change_sync`）、进入 / 退出隔离 Worktree
//!   （`session/worktree_enter` / `session/worktree_exit`），以及会话落盘后的第一条消息
//!   （`message/created`，补写被跳过的记账写入）。`cd` 与 Worktree 进出在动作返回前等待同步
//!   刷新事件完成，同一会话的刷新/写入经串行锁排序，避免恢复时的原始目录探测覆盖 Worktree
//!   分支。会话存活期间在 CodeAgent 之外换分支不会触发上述时点，下一次目录 / Worktree 变化或
//!   会话恢复时才刷新。
//! - 会话还没有落盘（只有 init 登记、磁盘上没有转录）时一律跳过：记账写入不制造空会话文件。
//! - 幂等：写入前先读当前值，相同则不落盘，避免每轮次或每次目录事件都追加一条
//!   `MetadataChanged`。
//!
//! 消费的服务：`SessionMetaService`；可选依赖 `GitService`。

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use context_management_contracts::session::service::SessionMetaService;
use context_management_contracts::session::session_meta::{
    MetaError, MetaValue, SetSessionMetaParams,
};
use context_management_contracts::session::session_meta_gitbranch::{
    GIT_BRANCH, GIT_BRANCH_PLUGIN_NAME,
};
use core_contracts::SessionId;
use git_contracts::{GitProvider, GitService};

use crate::codeagent::transcript::PendingInits;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session_meta_gitbranch";

/// 分支元数据值的规范形式：有分支写名字，没有分支写 `null`。
pub fn branch_value(branch: Option<&str>) -> MetaValue {
    branch.map_or(MetaValue::Null, |branch| {
        MetaValue::String(branch.to_owned())
    })
}

/// 会话当前分支的探测与落盘。
#[derive(Clone)]
pub struct SessionMetaGitBranch {
    meta: Arc<SessionMetaService>,
    git: Option<Arc<GitService>>,
    /// 待落盘的会话初始化登记表：还没有落盘的会话写不了元数据事实，先跳过。
    pending: PendingInits,
    /// per-session 串行锁：目录切换、Worktree 进出与事件订阅可能并发刷新同一会话的分支，
    /// 串行化后最后一次更新不会被较早开始、较晚结束的探测覆盖。
    locks: Arc<Mutex<HashMap<SessionId, Arc<tokio::sync::Mutex<()>>>>>,
}

impl SessionMetaGitBranch {
    /// 建立分支组件；git 服务缺席时不探测，也不写任何值。
    ///
    /// `pending` 用来识别「还没有落盘的会话」：这类会话的记账写入会先跳过，等第一条消息把会话
    /// 落盘之后再补写（见插件适配层对 `message/created` 的订阅）。
    pub fn new(
        meta: Arc<SessionMetaService>,
        git: Option<Arc<GitService>>,
        pending: PendingInits,
    ) -> Self {
        Self {
            meta,
            git,
            pending,
            locks: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// 回收某个会话的串行锁槽位：会话删除事件到达后调用，锁表不随会话数无限增长。
    pub fn forget_session(&self, session_id: &SessionId) {
        self.locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(session_id);
    }

    fn session_lock(&self, session_id: &SessionId) -> Arc<tokio::sync::Mutex<()>> {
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

    /// 按目录探测当前分支并写入；探测不到（git 服务缺席或调用失败）时保持元数据不动。
    pub async fn refresh(&self, session_id: &SessionId, directory: &Path) {
        if self.defer_if_unmaterialized(session_id) {
            return;
        }
        let lock = self.session_lock(session_id);
        let _serial = lock.lock().await;
        self.refresh_locked(session_id, directory).await;
    }

    /// 已持有本会话串行锁时按目录探测并写入分支。
    async fn refresh_locked(&self, session_id: &SessionId, directory: &Path) {
        let Some(branch) = self.lookup(directory).await else {
            return;
        };
        self.write(session_id, branch.as_deref()).await;
    }

    /// 已知分支时直接写入：进入隔离 Worktree 的分支由 Worktree 记录给出。
    pub async fn record(&self, session_id: &SessionId, branch: Option<&str>) {
        if self.defer_if_unmaterialized(session_id) {
            return;
        }
        let lock = self.session_lock(session_id);
        let _serial = lock.lock().await;
        self.write(session_id, branch).await;
    }

    /// 只在会话还没有分支记录时探测并写入：用于会话落盘后的第一条消息补写。
    ///
    /// 先读当前值，已有值（含"已判定没有分支"的 `null`）就什么都不做，因此每条消息只多一次内存
    /// 投影读，不会每轮都跑一次 git 探测。
    pub async fn refresh_if_absent(&self, session_id: &SessionId, directory: &Path) {
        if self.defer_if_unmaterialized(session_id) {
            return;
        }
        let lock = self.session_lock(session_id);
        let _serial = lock.lock().await;
        match self.stored(session_id).await {
            Ok(Some(_)) => {}
            Ok(None) => self.refresh_locked(session_id, directory).await,
            Err(error) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    error = ?error,
                    "session_git_branch_read_failed"
                );
            }
        }
    }

    /// 会话还没有落盘时跳过本次记账写入并按「稍后补写」返回 `true`。
    ///
    /// 元数据事实写进转录会把空会话的文件建出来，而记账写入不该制造会话文件；分支在会话落盘
    /// 之后的第一条消息由适配层补写。
    fn defer_if_unmaterialized(&self, session_id: &SessionId) -> bool {
        if !self.pending.is_pending(session_id) {
            return false;
        }
        true
    }

    /// 探测目录所在仓库的当前分支。
    ///
    /// 外层 `None` 表示无法判定（git 服务缺席或探测报错），内层 `None` 表示已判定但当前没有
    /// 分支（不是仓库，或游离 HEAD）。
    async fn lookup(&self, directory: &Path) -> Option<Option<String>> {
        let git = self.git.as_ref()?;
        match git.resolve_repo(directory).await {
            Ok(repo) => Some(repo.and_then(|repo| repo.current_branch)),
            Err(error) => {
                tracing::debug!(
                    target: LOG_TARGET,
                    reason = "resolve_repo",
                    error = ?error,
                    "session_git_branch_lookup_failed"
                );
                None
            }
        }
    }

    /// 把分支写进 session-meta；值没有变化时跳过，读不到当前值或写入失败只记日志。
    ///
    /// 写入走离线写入：创建钩子与 `cd` 都可能在会话尚未在本进程打开时触发。
    async fn write(&self, session_id: &SessionId, branch: Option<&str>) {
        let next = branch_value(branch);
        match self.stored(session_id).await {
            Ok(Some(current)) if current == next => return,
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    error = ?error,
                    "session_git_branch_read_failed"
                );
                return;
            }
        }
        let params = SetSessionMetaParams {
            session_id: session_id.clone(),
            plugin_name: GIT_BRANCH_PLUGIN_NAME.to_owned(),
            name: GIT_BRANCH.to_owned(),
            value: next,
            operation_id: None,
            expected_revision: None,
            expected_metadata_projection_revision: None,
        };
        if let Err(error) = self.meta.api.set_session_meta_detached(params).await {
            tracing::warn!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                error = ?error,
                "session_git_branch_write_failed"
            );
        }
    }

    /// 元数据里当前保存的分支值；键不存在时是 `Ok(None)`。
    async fn stored(&self, session_id: &SessionId) -> Result<Option<MetaValue>, MetaError> {
        self.meta
            .api
            .get_session_meta(session_id, GIT_BRANCH_PLUGIN_NAME, GIT_BRANCH)
            .await
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_meta_gitbranch/tests.rs"]
mod tests;
