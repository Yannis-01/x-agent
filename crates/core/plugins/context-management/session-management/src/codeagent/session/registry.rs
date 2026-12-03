//! `session` 插件的进程级会话注册表：已登记会话的上下文、消息日志与运行时状态。
//!
//! 注册表由 [`Session`](super::Session) 以读写锁持有；锁绝不跨 `await` 持有，异步步骤之间只传递
//! 值的副本。

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use context_management_contracts::session_management::context::context_token_meter::PermissionMode;
use context_management_contracts::session_management::session::SessionContext;
use core_contracts::{SessionId, WorkspaceId};
use tokio::sync::Mutex;

use super::message_log::MessageLog;

/// 会话持有的活动租约计数，按来源分维度统计。
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeaseCounts {
    /// 工具执行中的租约数。
    pub tool_exec: u32,
    /// 模型调用中的租约数。
    pub api_call: u32,
}

impl LeaseCounts {
    /// 租约总数。
    pub fn total(&self) -> u32 {
        self.tool_exec + self.api_call
    }
}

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
    /// 工作区 ID：同 `permission_mode`，登记状态保留给后续适配器。
    #[allow(dead_code, reason = "登记的运行期状态，当前查询路径从转录 init 读取")]
    pub workspace_id: Option<WorkspaceId>,
    /// 是否禁用持久化：禁用后不写转录、会话不可恢复。
    pub disable_persistence: bool,
    /// init 条目的 uuid：首条消息编辑的回退边界锚在它上面。没有落盘 init（禁用持久化）或
    /// 恢复时转录里没有带 uuid 的 init 条目时为 `None`。
    pub init_uuid: Option<String>,
    /// 会话级附加工作目录（只含调用方给出的已存在目录）。
    pub additional_directories: Vec<PathBuf>,
    /// 活动租约计数。
    pub leases: LeaseCounts,
    /// 最近一次活动时刻，空闲回收从此起算。
    pub last_activity: Instant,
    /// 是否已进入销毁流程：标记后不再接受新的消息写入，重复的销毁请求据此跳过。
    pub disposed: bool,
    /// 串行化该会话消息写入的异步锁。
    pub write_lock: Arc<Mutex<()>>,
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

    /// 已登记的会话 ID。
    pub fn ids(&self) -> Vec<SessionId> {
        self.sessions.keys().cloned().collect()
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session/registry/tests.rs"]
mod tests;
