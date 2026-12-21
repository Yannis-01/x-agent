//! 会话转录的内存侧缓存：`create_session` 只在进程内登记 init 与工作目录，会话在第一条 user 消息
//! 写入前以内存转录运行，所有条目按修订顺序缓存在这里，不触碰磁盘。
//!
//! 登记表以 [`PendingInits`] 的名义发布为 Cordis 服务（`Service` 实现在
//! `plugin/codeagent/transcript.rs`，业务模块不引 SDK）。[`Transcript`](super::Transcript) 把握同一
//! 份状态：第一条 user 消息写入时把 init、缓存条目与本次消息按顺序物化到磁盘，然后丢弃登记，
//! 之后写入直接落盘。
//!
//! 登记的生命周期与注册表条目一致：创建失败 / Future 被取消、会话关闭、会话删除都会丢弃登记；
//! 物化成功同样丢弃。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use context_management_contracts::transcript::transcript::{
    AppendReceipt, EntryInput, EntryValue, OperationId, Revision, TranscriptError,
};
use core_contracts::SessionId;
use serde_json::Value;
use uuid::Uuid;

/// 一条暂存在内存里的条目：条目值已带外层信封与 uuid，物化时按原顺序交给后端。
#[derive(Debug, Clone)]
pub struct PendingEntry {
    value: EntryValue,
    operation_id: Option<OperationId>,
    receipt: AppendReceipt,
}

impl PendingEntry {
    pub(crate) fn value(&self) -> &EntryValue {
        &self.value
    }

    pub(crate) fn operation_id(&self) -> Option<&OperationId> {
        self.operation_id.as_ref()
    }

    pub(crate) fn receipt(&self) -> &AppendReceipt {
        &self.receipt
    }
}

/// 一条待落盘的会话初始化：init 条目、建转录落点与内存缓冲的条目。
#[derive(Debug, Clone)]
pub struct PendingInit {
    /// 建转录时的工作目录；`cd` 之后是切换后的目录。
    working_directory: PathBuf,
    /// 父会话：子代理形态的落点折叠进父会话目录。
    parent_session_id: Option<SessionId>,
    /// init 条目，物化时原样交给转录后端。
    entry: EntryInput,
    /// 首条 user 消息之前被缓冲的条目。
    buffered: Vec<PendingEntry>,
    /// init 是否已经写入后端（物化中途失败后重试时避免重复写 init）。
    initialized: bool,
    /// 下一条条目的内存修订号；init 计划占用修订 0，缓冲条目从 1 开始。
    next_revision: Revision,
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

    /// init 条目的副本，用于物化时追加。
    pub(crate) fn entry_clone(&self) -> EntryInput {
        self.entry.clone()
    }

    pub(crate) fn buffered(&self) -> &[PendingEntry] {
        &self.buffered
    }

    pub(crate) fn initialized(&self) -> bool {
        self.initialized
    }

    pub(crate) fn next_revision(&self) -> Revision {
        self.next_revision
    }
}

/// 进程级待落盘会话登记表；克隆共享同一份状态。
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
                buffered: Vec::new(),
                initialized: false,
                next_revision: 1,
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

    /// 在内存缓冲里追加一条条目；会话不在待落盘状态时返回 `None`。
    ///
    /// 生成并补入条目顶层 `uuid`，确保内存回执与最终落盘采用同一个标识。
    pub(crate) fn buffer_entry(
        &self,
        session_id: &SessionId,
        value: &EntryValue,
        expected_revision: Option<Revision>,
        operation_id: &Option<OperationId>,
    ) -> Option<Result<AppendReceipt, TranscriptError>> {
        let mut value = value.clone();
        let mut entries = self.entries();
        let pending = entries.get_mut(session_id)?;
        if let Some(expected) = expected_revision
            && expected != pending.next_revision
        {
            return Some(Err(TranscriptError::StaleRevision {
                expected,
                actual: pending.next_revision,
            }));
        }
        if let Some(operation_id) = operation_id.as_deref()
            && let Some(existing) = pending
                .buffered
                .iter()
                .find(|entry| entry.operation_id.as_deref() == Some(operation_id))
        {
            return Some(Ok(existing.receipt.clone()));
        }
        let uuid = value
            .get("uuid")
            .and_then(Value::as_str)
            .filter(|uuid| !uuid.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                let uuid = Uuid::new_v4().to_string();
                if let Some(fields) = value.as_object_mut() {
                    fields.insert("uuid".to_owned(), Value::String(uuid.clone()));
                }
                uuid
            });
        let revision = pending.next_revision;
        let receipt = AppendReceipt {
            entry_seq: revision,
            revision,
            receipt_id: format!("{}:{revision}", session_id.as_str()),
            uuid,
        };
        pending.buffered.push(PendingEntry {
            value,
            operation_id: operation_id.clone(),
            receipt: receipt.clone(),
        });
        pending.next_revision = revision.saturating_add(1);
        Some(Ok(receipt))
    }

    /// 记录 init 已成功写入后端，后续重试不再重复写 init。
    pub(crate) fn mark_initialized(&self, session_id: &SessionId) {
        if let Some(pending) = self.entries().get_mut(session_id) {
            pending.initialized = true;
        }
    }

    /// 丢弃已经成功写入后端的第一条缓冲条目。
    pub(crate) fn pop_first_buffered(&self, session_id: &SessionId) {
        if let Some(pending) = self.entries().get_mut(session_id)
            && !pending.buffered.is_empty()
        {
            pending.buffered.remove(0);
        }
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
