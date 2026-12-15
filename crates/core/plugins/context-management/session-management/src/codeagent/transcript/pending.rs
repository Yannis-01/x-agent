//! 会话转录的延迟初始化：`create_session` 只在进程内登记 init 条目，磁盘上的转录文件在会话第一次
//! 真实写入时才创建。
//!
//! 登记表以 [`PendingInits`] 的名义发布为 Cordis 服务（`Service` 实现在
//! `plugin/codeagent/transcript.rs`，业务模块不引 SDK）。[`Transcript`](super::Transcript) 把握同一
//! 份状态：它在 `append_entry` 之前把登记的 init 物化到磁盘，因此 init 恒为转录首条记录，其它
//! 写入保持各自原有顺序。
//!
//! 登记的生命周期与注册表条目一致：创建失败 / Future 被取消、会话关闭、会话删除都会丢弃登记；
//! 物化成功同样丢弃。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use context_management_contracts::transcript::transcript::EntryInput;
use core_contracts::SessionId;

/// 一条待落盘的会话初始化：init 条目与建转录所需的落点。
#[derive(Debug, Clone)]
pub struct PendingInit {
    /// 建转录时的工作目录；`cd` 之后是切换后的目录。
    working_directory: PathBuf,
    /// 父会话：子代理形态的落点折叠进父会话目录。
    parent_session_id: Option<SessionId>,
    /// init 条目，物化时原样交给转录后端。
    entry: EntryInput,
}

impl PendingInit {
    /// 建转录的落点目录。
    pub(crate) fn working_directory(&self) -> &Path {
        &self.working_directory
    }

    /// 建转录时的父会话。
    pub(crate) fn parent_session_id(&self) -> Option<&SessionId> {
        self.parent_session_id.as_ref()
    }

    /// 取出 init 条目。
    pub(crate) fn entry(self) -> EntryInput {
        self.entry
    }
}

/// 进程级待落盘初始化登记表；克隆共享同一份状态。
#[derive(Clone, Default)]
pub struct PendingInits {
    entries: Arc<Mutex<HashMap<SessionId, PendingInit>>>,
}

impl PendingInits {
    /// 登记表本身只是内存映射：中毒后按最后一次写入的内容继续，不升级成会话级故障。
    fn entries(&self) -> MutexGuard<'_, HashMap<SessionId, PendingInit>> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 登记一条待落盘的初始化。同 ID 覆盖：同一 ID 重新登记时以新会话的落点为准。
    ///
    /// 禁用持久化的会话没有待落盘的 init，不会调用这里。
    pub fn defer(
        &self,
        session_id: &SessionId,
        working_directory: PathBuf,
        parent_session_id: Option<SessionId>,
        entry: EntryInput,
    ) {
        self.entries().insert(
            session_id.clone(),
            PendingInit {
                working_directory,
                parent_session_id,
                entry,
            },
        );
    }

    /// 会话是否还没有落盘。
    pub fn is_pending(&self, session_id: &SessionId) -> bool {
        self.entries().contains_key(session_id)
    }

    /// 取待落盘初始化的副本；没有登记时为 `None`。
    pub(crate) fn get(&self, session_id: &SessionId) -> Option<PendingInit> {
        self.entries().get(session_id).cloned()
    }

    /// 丢弃登记，返回此前是否有登记。
    pub fn forget(&self, session_id: &SessionId) -> bool {
        self.entries().remove(session_id).is_some()
    }

    /// `cd` 之后更新落点目录；返回是否命中待落盘的会话（`false` 表示会话已经落盘或没有登记）。
    pub(crate) fn relocate(&self, session_id: &SessionId, working_directory: &Path) -> bool {
        match self.entries().get_mut(session_id) {
            Some(pending) => {
                pending.working_directory = working_directory.to_path_buf();
                true
            }
            None => false,
        }
    }

    /// 已登记的会话数。
    pub fn len(&self) -> usize {
        self.entries().len()
    }

    /// 是否没有待落盘的会话。
    pub fn is_empty(&self) -> bool {
        self.entries().is_empty()
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/transcript/pending/tests.rs"]
mod tests;
