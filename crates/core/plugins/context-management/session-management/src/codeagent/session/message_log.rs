//! `session` 插件的消息操作日志：以操作历史驱动消息视图的修订仲裁与精确快照。

use context_management_contracts::session::{Message, MessageId, MessageRevision};

/// 一次消息视图编辑。`start`/`end` 是含首尾的下标区间；`Insert { at }` 表示插入到下标 `at`
/// 之前，`at == len` 即追加。
///
/// 编辑点之后的消息会被重写到转录链的新节点上，因此 `Replace`/`Insert`/`Delete` 以 `rewritten`
/// 记录它们的新 uuid：编辑完成后视图的**最后 `rewritten.len()` 条**消息依次采用这些 uuid，
/// 快照重放由此与转录链保持一致。
#[derive(Clone)]
pub(crate) enum Op {
    Append(Vec<Message>),
    Replace {
        start: usize,
        end: usize,
        with: Vec<Message>,
        rewritten: Vec<String>,
    },
    Insert {
        at: usize,
        messages: Vec<Message>,
        rewritten: Vec<String>,
    },
    Delete {
        start: usize,
        end: usize,
        rewritten: Vec<String>,
    },
    Rewind {
        keep: usize,
    },
}

/// 内存中的消息视图及其操作历史：每次 `apply` 推进修订号并记录操作，任意历史修订都可由
/// 操作重放得到精确快照。
#[derive(Default)]
pub(crate) struct MessageLog {
    view: Vec<Message>,
    revision: u64,
    ops: Vec<(u64, Op)>,
}

impl MessageLog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn view(&self) -> &[Message] {
        &self.view
    }

    /// 消息在当前视图中的下标；视图里没有该消息时为 `None`。
    pub fn position(&self, id: &MessageId) -> Option<usize> {
        self.view.iter().position(|message| &message.id == id)
    }

    /// 消息在当前视图里最后一次出现的下标；视图里没有该消息时为 `None`。
    ///
    /// 一次模型回复的每个内容块各写入一条消息、共用同一个消息标识，所以同一条消息在视图里
    /// 可能是连续的多行。按标识定位一整条消息时，起点取 [`Self::position`]、终点取这里。
    pub fn last_position(&self, id: &MessageId) -> Option<usize> {
        self.view.iter().rposition(|message| &message.id == id)
    }

    /// 应用一次操作并返回新修订号。调用方须先用 [`Self::position`] 校验下标。
    ///
    /// # Panics
    ///
    /// `Replace`/`Delete` 的区间与 `Insert` 的 `at` 超出当前视图时 panic；`Rewind` 的 `keep`
    /// 超出视图长度则视为无操作。`rewritten` 多于视图里的消息时多出的部分忽略。
    pub fn apply(&mut self, op: Op) -> u64 {
        match &op {
            Op::Append(messages) => self.view.extend(messages.iter().cloned()),
            Op::Replace {
                start,
                end,
                with,
                rewritten,
            } => {
                self.view.splice(*start..=*end, with.iter().cloned());
                self.rewrite_tail(rewritten);
            }
            Op::Insert {
                at,
                messages,
                rewritten,
            } => {
                self.view.splice(*at..*at, messages.iter().cloned());
                self.rewrite_tail(rewritten);
            }
            Op::Delete {
                start,
                end,
                rewritten,
            } => {
                self.view.drain(*start..=*end);
                self.rewrite_tail(rewritten);
            }
            Op::Rewind { keep } => self.view.truncate(*keep),
        }
        self.revision += 1;
        self.ops.push((self.revision, op));
        self.revision
    }

    /// 把视图最后 `uuids.len()` 条消息的 uuid 换成 `uuids` 里的值（按顺序对应）。
    fn rewrite_tail(&mut self, uuids: &[String]) {
        for (message, uuid) in self.view.iter_mut().rev().zip(uuids.iter().rev()) {
            message.uuid = uuid.clone();
        }
    }

    /// 指定修订处的消息快照；`revision` 超过当前修订时为 `None`。
    pub fn view_at(&self, revision: u64) -> Option<Vec<Message>> {
        if revision > self.revision {
            return None;
        }
        let mut replay = MessageLog::new();
        for (op_revision, op) in &self.ops {
            if *op_revision <= revision {
                replay.apply(op.clone());
            }
        }
        Some(replay.view)
    }
}

/// 修订号对应的修订标识：`revision_id` 为修订号的十进制字符串。
pub fn revision_id(revision: u64) -> MessageRevision {
    MessageRevision {
        revision_id: revision.to_string(),
    }
}

/// 修订标识对应的修订号；`revision_id` 不是十进制 `u64` 时为 `None`。
pub fn revision_number(id: &MessageRevision) -> Option<u64> {
    id.revision_id.parse().ok()
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session/message_log/tests.rs"]
mod tests;
