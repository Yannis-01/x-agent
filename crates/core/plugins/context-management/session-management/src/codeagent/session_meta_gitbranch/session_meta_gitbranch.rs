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
//!   工作目录切换（`session/cwd_change`）、进入 / 退出隔离 Worktree（`session/worktree_enter`
//!   / `session/worktree_exit`）。进入 Worktree 时分支由 Worktree 记录直接给出，不必再跑一次
//!   git。会话存活期间在 CodeAgent 之外换分支不会触发上述时点，下一次目录 / Worktree 变化或
//!   会话恢复时才刷新。
//! - 幂等：写入前先读当前值，相同则不落盘，避免每轮次或每次目录事件都追加一条
//!   `MetadataChanged`。
//!
//! 消费的服务：`SessionMetaService`；可选依赖 `GitService`。

use std::path::Path;
use std::sync::Arc;

use context_management_contracts::session::service::SessionMetaService;
use context_management_contracts::session::session_meta::{
    MetaError, MetaValue, SetSessionMetaParams,
};
use context_management_contracts::session::session_meta_gitbranch::{
    GIT_BRANCH, GIT_BRANCH_PLUGIN_NAME,
};
use core_contracts::SessionId;
use git_contracts::{GitProvider, GitService};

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
}

impl SessionMetaGitBranch {
    /// 建立分支组件；git 服务缺席时不探测，也不写任何值。
    pub fn new(meta: Arc<SessionMetaService>, git: Option<Arc<GitService>>) -> Self {
        Self { meta, git }
    }

    /// 按目录探测当前分支并写入；探测不到（git 服务缺席或调用失败）时保持元数据不动。
    pub async fn refresh(&self, session_id: &SessionId, directory: &Path) {
        let Some(branch) = self.lookup(directory).await else {
            return;
        };
        self.write(session_id, branch.as_deref()).await;
    }

    /// 已知分支时直接写入：进入隔离 Worktree 的分支由 Worktree 记录给出。
    pub async fn record(&self, session_id: &SessionId, branch: Option<&str>) {
        self.write(session_id, branch).await;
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
