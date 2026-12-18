//! `session` 插件的进程级会话注册表：已登记会话的上下文、消息日志与运行时状态。
//!
//! 注册表由 [`Session`](super::Session) 以读写锁持有；锁绝不跨 `await` 持有，异步步骤之间只传递
//! 值的副本。

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use context_management_contracts::context::context_token_meter::PermissionMode;
use context_management_contracts::session::{ParentType, SessionContext};
use core_contracts::SessionId;
use tokio::sync::Mutex;

use super::message_log::MessageLog;

/// 一个已登记会话在内存中的全部状态。
pub(crate) struct SessionEntry {
    /// 会话上下文。
    pub context: SessionContext,
    /// 消息操作日志。
    pub log: MessageLog,
    /// 代次：每次登记分配一个新的代次，同一会话 ID 重新登记后代次不同。
    pub generation: u64,
    /// 会话的创建时刻（epoch 毫秒）：新建时取首次时钟读数，恢复时取转录记录的原始创建时间；
    /// `0` 表示旧转录没有可靠时间（未知），不得用恢复时刻顶替。
    pub created_at_ms: u64,
    /// 权限模式：登记的运行期状态；当前查询路径从转录 init 读取，这里保留给后续适配器。
    #[allow(dead_code, reason = "登记的运行期状态，当前查询路径从转录 init 读取")]
    pub permission_mode: PermissionMode,
    /// 是否禁用持久化：禁用后不写转录、会话不可恢复。
    pub disable_persistence: bool,
    /// 是否已进入销毁流程：标记后不再接受新的消息写入，重复的销毁请求据此跳过。
    pub disposed: bool,
    /// 父子关系类型：`Some(ParentType::Parent)` 是派发形态的子代理会话（转录挂在父会话目录的
    /// `subagents/` 下），父会话关闭时连带收尾；`ForkRoot` 之类派生出来但独立的会话，以及旧转录
    /// 缺 `parentType` 的会话都是 `None`，不随父会话关闭。
    pub parent_type: Option<ParentType>,
    /// 串行化该会话消息写入的异步锁。
    pub write_lock: Arc<Mutex<()>>,
}

impl SessionEntry {
    /// 会话工作区的主工作目录；登记的 `cwd` 缺席时回退到创建时的工作目录。
    ///
    /// 转录条目的 `cwd` 字段与会话查询响应的目录字段需要一个"当前工作目录"的路径表示，消息写入
    /// 与查询都经这里取值。`NOTE(workspace-reserved)`：工作区标识是契约保留字段，不参与目录定位
    /// （`系统设计-内核-上下文-会话-会话数据管理.md` §session.get「契约保留，当前不参与定位」）；
    /// 创建与恢复都会按「cwd 缺省回退 process.cwd()」把 `workspace.cwd` 填好，回退分支只服务
    /// 手工登记的旧条目。
    pub(crate) fn workspace_cwd(&self) -> &Path {
        workspace_cwd(&self.context)
    }
}

/// 会话上下文的当前工作目录：取工作区的 `cwd`，登记值缺席时回退到创建时的工作目录
/// （`NOTE(workspace-reserved)`）。登记事件作用域等只拿到上下文、还没有条目的场合经这里取值。
pub(super) fn workspace_cwd(context: &SessionContext) -> &Path {
    context
        .workspace
        .cwd
        .as_deref()
        .unwrap_or(context.original_cwd.as_path())
}

/// 会话事件作用域绑定的工作区目录：会话的真实工作目录（`session_cwd`）。
///
/// 当前工作目录（[`workspace_cwd`]）会被 worktree 的临时切换换掉，作用域按它绑定会让会话归属
/// 随 worktree 漂移；真实工作目录只有 `cd` 改，因此作用域只在 `cd` 后由 `session-meta-cwd`
/// 改绑。旧数据没有真实目录（空路径）时回退当前工作目录。
pub(super) fn scope_cwd(context: &SessionContext) -> &Path {
    if context.session_cwd.as_os_str().is_empty() {
        return workspace_cwd(context);
    }
    context.session_cwd.as_path()
}

/// 已登记会话的集合：会话 ID → 条目。
#[derive(Default)]
pub(crate) struct Registry {
    sessions: HashMap<SessionId, SessionEntry>,
}

impl Registry {
    /// 读取已登记的会话。
    pub fn get(&self, session_id: &SessionId) -> Option<&SessionEntry> {
        self.sessions.get(session_id)
    }

    /// 可变地读取已登记的会话。
    pub fn get_mut(&mut self, session_id: &SessionId) -> Option<&mut SessionEntry> {
        self.sessions.get_mut(session_id)
    }

    /// 登记会话；ID 已登记时保留原条目并返回 `false`。
    pub fn insert(&mut self, entry: SessionEntry) -> bool {
        match self.sessions.entry(entry.context.session_id.clone()) {
            Entry::Occupied(_) => false,
            Entry::Vacant(slot) => {
                slot.insert(entry);
                true
            }
        }
    }

    /// 移除会话并返回它的条目。
    pub fn remove(&mut self, session_id: &SessionId) -> Option<SessionEntry> {
        self.sessions.remove(session_id)
    }

    /// 已登记的会话数。
    pub fn len(&self) -> usize {
        self.sessions.len()
    }

    /// 各已登记会话的当前工作目录；工作区只有标识、没有目录的会话不参与。
    pub(super) fn live_directories(&self) -> Vec<PathBuf> {
        self.sessions
            .values()
            .filter(|entry| !entry.disposed)
            .filter_map(|entry| {
                entry
                    .context
                    .workspace
                    .cwd
                    .as_deref()
                    .map(Path::to_path_buf)
            })
            .collect()
    }

    /// 挂在 `root` 下面的全部已登记子代理会话，按「深层在前、直接下级最后」排列。
    ///
    /// 父子关系取自登记条目的 `parent_session_id`；只收 `parent_type` 为 `ParentType::Parent` 的
    /// 那些：`fork_session` 派生出来的分支（`ForkRoot`）是独立会话，缺 `parentType` 的旧转录同样按
    /// 独立处理，两者都不该随父会话消失，其下级也不经它继续下探。未登记的下级没有内存状态可销毁，
    /// 同样查不到。
    ///
    /// 关闭方按返回顺序逐个销毁、最后销毁 `root` 自己，下级的收尾就发生在父会话还在的时候。
    ///
    /// 自指与环由 `visited` 挡住：`root` 不会出现在结果里，每个会话最多一次。同层的兄弟按会话 ID
    /// 字母序，结果与 `HashMap` 的遍历顺序无关。
    pub(super) fn descendants(&self, root: &SessionId) -> Vec<SessionId> {
        let mut visited = HashSet::from([root.clone()]);
        let mut frontier = vec![root.clone()];
        let mut levels: Vec<Vec<SessionId>> = Vec::new();
        while let Some(parent) = frontier.pop() {
            let mut children: Vec<SessionId> = Vec::new();
            for (session_id, entry) in &self.sessions {
                if entry.context.parent_session_id.as_ref() != Some(&parent) {
                    continue;
                }
                if entry.parent_type != Some(ParentType::Parent) {
                    continue;
                }
                if visited.insert(session_id.clone()) {
                    children.push(session_id.clone());
                }
            }
            children.sort_by(|left, right| left.as_str().cmp(right.as_str()));
            frontier.extend(children.iter().cloned());
            if !children.is_empty() {
                levels.push(children);
            }
        }
        // 某个会话的子级恒在比它更晚的一次收集里，因此反转后每个子级都排在它的父级之前。
        levels.into_iter().rev().flatten().collect()
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session/registry/tests.rs"]
mod tests;
