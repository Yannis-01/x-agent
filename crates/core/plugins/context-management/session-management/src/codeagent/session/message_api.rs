//! `session` 插件的消息操作：追加、替换、插入、删除、回退，以及消息视图的精确快照读取。
//!
//! 每次写入都走同一条流程：
//!
//! 1. 读注册表，取会话的写锁与持久化开关：会话未登记，或已进入销毁流程 →
//!    [`MessageWriteError::SessionNotFound`]（不等锁，立即拒绝）；
//! 2. 取该会话的写锁——克隆 `Arc` 后先释放注册表锁再 `lock().await`，同一会话的写入由此串行；
//! 3. 重新查表并做修订仲裁：会话已被销毁（含已进入销毁流程）→ `SessionNotFound`；
//!    `expected_revision` 与当前修订不一致 → `StaleRevision`；
//! 4. 校验入参（区间、锚点、消息内容），补全消息，算出要持久化的条目与视图操作；
//! 5. 持久化：禁用持久化时跳过；否则逐条 `append_entry`。边界之前失败时视图不变；回退边界已落盘
//!    而后续条目失败时，磁盘上的活动链已在编辑点截断，内存以一次回退对齐磁盘；
//! 6. 应用视图操作，修订 +1；
//!    随后发布消息事件：每条新追加的消息一次 `message/created`，每条被删除或回退移除的消息一次
//!    `message/removed`（插入、替换不算追加，也不移除消息，不发布这两种事件）。两种事件都带上
//!    消息本身，订阅方不必回读会话；
//!
//! 消息的 `is_persist` 与 `is_mute` 分别控制两件事：
//!
//! - `is_persist == false`：消息不写转录（第 4、5 步），只留在当前进程的内存视图里，重启后从
//!   转录恢复时不再出现。编辑类写入的边界锚点会跳过这些消息，指向前一条真实存在过的条目；
//! - `is_mute == true`：消息不让上层感知，第 6 步不发布它的 `message/created` 与
//!   `message/removed`；消息本身仍按 `is_persist` 落盘、仍在视图里可见。
//! 7. 返回回执：`entry_seq` 与 `revision` 都是新的会话修订，`receipt_id` 为 `{session_id}:{revision}`，
//!    `uuid` 取首条写入消息的 uuid，没有写入消息时取回退边界的 uuid。
//!
//! 只有走完第 6 步的写入才发布事件。持久化以错误结束时，即便内存视图已按落盘的前缀对齐
//! （见第 5 步），也不发布任何消息事件：这次写入对调用方而言没有成功。
//!
//! 编辑（替换/插入/删除/回退）不改写旧条目：先写一条回退边界，`anchor` 指向编辑点的前一条消息
//! （编辑点为首条时锚在 init 条目上；没有 init 时无锚，开启新链），再写新消息，最后把编辑点之后的消息**重写**到链尾（保留
//! `id` 与 `timestamp`，换新 uuid）。旧的后续条目因此成为回溯不可达的死分支。
//!
//! 注册表锁绝不跨 `await` 持有：持久化在锁释放后进行，应用视图操作前重新查表。
//! `lifecycle.rs` 的 `reset_messages` 复用这里的取锁、重新查表、持久化与应用步骤（同一条写锁纪律）。

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use context_management_contracts::session::session_revert::events::{
    MessageRemovedPayload, RemovedMessageInfo,
};
use context_management_contracts::session::{
    AppendMessageError, DeleteMessageError, InsertMessageError, Message, MessageCreatedPayload,
    MessageId, MessageKind, MessageRange, MessageRevision, MessageView, MessageWriteError,
    ReplaceMessageError, RewindMessageError, SessionError,
};
use context_management_contracts::transcript::transcript::{
    AppendReceipt, EntryInput, RevertAnchor, RevertBoundaryInput,
};
use core_contracts::SessionId;
use tokio::sync::Mutex;
use uuid::Uuid;

use super::codec::{chain_input, message_entry};
use super::message_log::{MessageLog, Op, revision_id, revision_number};
use super::registry::SessionEntry;
use super::session::{Session, map_write_error, registry_poisoned_write};

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session";

/// 一次消息写入算好的内容。
struct WritePlan {
    /// 要持久化的条目，按写入顺序。
    entries: Vec<EntryInput>,
    /// 持久化成功后应用到消息日志的操作。
    op: Op,
    /// 回执用的 uuid：首条写入消息的 uuid。本次不写入消息（回退，或删除到末尾）时为 `None`，
    /// 回执改取回退边界的 uuid。
    receipt_uuid: Option<String>,
    /// 以回退边界开头的写入（替换/插入/删除/回退）的编辑点下标；纯追加为 `None`。
    edit_point: Option<usize>,
    /// 本次会写入转录的消息，按写入顺序，不含回退边界。`is_persist == false` 的消息不在其中；
    /// 失败时用它把已落盘的部分同步进内存视图。
    persisted: Vec<Message>,
    /// 写入成功后要发布的 `message/created` 事件载荷，按消息顺序。
    created: Vec<MessageCreatedPayload>,
    /// 写入成功后要发布的 `message/removed` 事件载荷，按视图顺序。
    removed: Vec<MessageRemovedPayload>,
}

/// 持久化中途失败：写入错误，以及失败前已经落盘的条目数。
pub(super) struct PersistFailure {
    /// 写入错误（已按 [`map_write_error`] 映射）。
    pub(super) error: MessageWriteError,
    /// 失败前已经落盘的条目数。
    landed: usize,
}

/// 一条被删除或回退移除的消息对应的 `message/removed` 事件载荷，带上被移除的消息本身。
fn removed_payload(entry: &SessionEntry, message: &Message) -> MessageRemovedPayload {
    MessageRemovedPayload {
        session_id: entry.context.session_id.clone(),
        message_id: message.id.clone(),
        info: Some(RemovedMessageInfo {
            uuid: message.uuid.clone(),
            message: message.clone(),
        }),
    }
}

/// 从原写入计划中取出已确认落盘的消息（编辑类计划的首条是回退边界，它不进入消息视图）。
fn committed_messages(op: &Op, landed: usize, persisted: &[Message]) -> Vec<Message> {
    match op {
        Op::Append(_) => persisted.iter().take(landed).cloned().collect(),
        Op::Replace { .. } | Op::Insert { .. } | Op::Delete { .. } => {
            // 边界占第一条，其后才是消息条目。
            persisted
                .iter()
                .take(landed.saturating_sub(1))
                .cloned()
                .collect()
        }
        Op::Rewind { .. } => Vec::new(),
    }
}

impl Session {
    /// 读取消息视图：`revision` 为 `None` 时返回最新修订；`Some(r)` 返回修订 `r` 的精确快照，
    /// `r` 不是已到达的修订时返回 `InvalidInput`。
    pub(super) fn messages(
        &self,
        session_id: &SessionId,
        revision: Option<&MessageRevision>,
    ) -> Result<MessageView, SessionError> {
        // 外层 `Err` 是会话未登记；内层是指定修订能否取到快照。
        self.with_entry(session_id, |entry| match revision {
            None => Ok(MessageView {
                revision: revision_id(entry.log.revision()),
                messages: entry.log.view().to_vec(),
            }),
            Some(revision) => revision_number(revision)
                .and_then(|number| entry.log.view_at(number))
                .ok_or_else(|| unknown_revision(revision))
                .map(|messages| MessageView {
                    revision: revision.clone(),
                    messages,
                }),
        })?
    }

    /// 追加一条消息；流程见模块文档。
    pub(super) async fn append_message(
        &self,
        session_id: &SessionId,
        message: Message,
        expected_revision: Option<MessageRevision>,
    ) -> Result<AppendReceipt, AppendMessageError> {
        self.write(
            session_id,
            expected_revision,
            AppendMessageError::Write,
            |entry| {
                self.plan_append(entry, vec![message], true)
                    .map_err(AppendMessageError::InvalidMessage)
            },
        )
        .await
    }

    /// 用新消息替换闭区间内的消息；流程见模块文档。
    pub(super) async fn replace_message(
        &self,
        session_id: &SessionId,
        range: MessageRange,
        messages: Vec<Message>,
        expected_revision: Option<MessageRevision>,
    ) -> Result<AppendReceipt, ReplaceMessageError> {
        self.write(
            session_id,
            expected_revision,
            ReplaceMessageError::Write,
            |entry| self.plan_replace(entry, range, messages),
        )
        .await
    }

    /// 在锚点消息之前插入消息；`before_message_id` 为 `None` 时追加到末尾。流程见模块文档。
    pub(super) async fn insert_message(
        &self,
        session_id: &SessionId,
        before_message_id: Option<MessageId>,
        messages: Vec<Message>,
        expected_revision: Option<MessageRevision>,
    ) -> Result<AppendReceipt, InsertMessageError> {
        self.write(
            session_id,
            expected_revision,
            InsertMessageError::Write,
            |entry| self.plan_insert(entry, before_message_id, messages),
        )
        .await
    }

    /// 删除闭区间内的消息；流程见模块文档。
    pub(super) async fn delete_message(
        &self,
        session_id: &SessionId,
        range: MessageRange,
        expected_revision: Option<MessageRevision>,
    ) -> Result<AppendReceipt, DeleteMessageError> {
        self.write(
            session_id,
            expected_revision,
            DeleteMessageError::Write,
            |entry| self.plan_delete(entry, range),
        )
        .await
    }

    /// 回退：移除锚点消息及其之后的全部消息；流程见模块文档。
    pub(super) async fn rewind_message(
        &self,
        session_id: &SessionId,
        message_id: MessageId,
        expected_revision: Option<MessageRevision>,
    ) -> Result<AppendReceipt, RewindMessageError> {
        self.write(
            session_id,
            expected_revision,
            RewindMessageError::Write,
            |entry| self.plan_rewind(entry, message_id),
        )
        .await
    }

    /// 消息写入的共同流程（模块文档 ①–⑦）。`plan` 在修订校验之后算出要写入的内容，`wrap` 把
    /// 写入错误包进调用方的错误类型。
    async fn write<E>(
        &self,
        session_id: &SessionId,
        expected_revision: Option<MessageRevision>,
        wrap: fn(MessageWriteError) -> E,
        plan: impl FnOnce(&SessionEntry) -> Result<WritePlan, E>,
    ) -> Result<AppendReceipt, E> {
        // ① 读注册表找到会话，取它的写锁与持久化开关（会话生命周期内不变）；注册表锁随语句块释放。
        //    已进入销毁流程的会话不等锁，立即拒绝：dispose 正持有写锁 flush 转录。
        let (write_lock, disable_persistence) = self
            .read_entry(session_id, lock_target)
            .map_err(wrap)?
            .map_err(wrap)?;
        // ② 注册表锁已随 ① 释放，在这里等待该会话的写锁。
        let _serialized = write_lock.lock().await;
        // ③ 重新查表：条目仍是这把写锁的会话，且未进入销毁流程。
        // ④ 修订仲裁通过后，校验入参并算出要持久化的条目与视图操作。
        let planned = self.read_entry(session_id, |entry| {
            live_entry(entry, &write_lock).map_err(wrap)?;
            check_revision(entry.log.revision(), expected_revision.as_ref()).map_err(wrap)?;
            plan(entry)
        });
        let WritePlan {
            entries,
            op,
            receipt_uuid,
            edit_point,
            persisted,
            created,
            removed,
        } = planned.map_err(wrap)??;
        // ⑤ 持久化。
        let first_entry_uuid = match self.persist(session_id, entries, disable_persistence).await {
            Ok(first_entry_uuid) => first_entry_uuid,
            Err(failure) => {
                // 已落盘的前缀要同步进内存视图；会话此时已被移除的话无从对齐，只返回写入错误。
                if failure.landed > 0 {
                    let committed = committed_messages(&op, failure.landed, &persisted);
                    let _ = self.update_locked_entry(session_id, &write_lock, |entry| {
                        if let Some(edit_point) = edit_point {
                            if matches!(op, Op::Rewind { .. }) {
                                entry.log.apply(Op::Rewind { keep: edit_point })
                            } else {
                                let end = entry.log.view().len().saturating_sub(1);
                                entry.log.apply(Op::Replace {
                                    start: edit_point,
                                    end,
                                    with: committed,
                                    rewritten: Vec::new(),
                                })
                            }
                        } else if committed.is_empty() {
                            entry.log.revision()
                        } else {
                            entry.log.apply(Op::Append(committed))
                        }
                    });
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = session_id.as_str(),
                        edit_point = ?edit_point,
                        landed = failure.landed,
                        error = ?failure.error,
                        "session_edit_truncated_after_persist_failure"
                    );
                }
                return Err(wrap(failure.error));
            }
        };
        // ⑥
        let revision = self
            .update_locked_entry(session_id, &write_lock, |entry| entry.log.apply(op))
            .map_err(wrap)?;
        // 视图已更新，此时发布消息事件：订阅方读到的视图包含这次写入的结果。`is_mute` 的消息
        // 不让上层感知：它们既不产生 `message/created`，被移除时也不产生 `message/removed`。
        for payload in created {
            if payload.message.is_mute {
                continue;
            }
            self.inner.events.message_created(payload);
        }
        for payload in removed {
            if payload
                .info
                .as_ref()
                .is_some_and(|info| info.message.is_mute)
            {
                continue;
            }
            self.inner.events.message_removed(payload);
        }
        // ⑦
        Ok(AppendReceipt {
            entry_seq: revision,
            revision,
            receipt_id: format!("{session_id}:{revision}"),
            uuid: receipt_uuid.or(first_entry_uuid).unwrap_or_default(),
        })
    }

    /// ⑤ 持久化：逐条追加到转录，返回首条条目经转录层采用的 uuid（没有写入消息时即回退边界的
    /// uuid）；禁用持久化时跳过并返回 `None`。中途失败时带回失败前已落盘的条目数。
    pub(super) async fn persist(
        &self,
        session_id: &SessionId,
        entries: Vec<EntryInput>,
        disable_persistence: bool,
    ) -> Result<Option<String>, PersistFailure> {
        if disable_persistence {
            return Ok(None);
        }
        let transcript = &self.inner.transcript.api;
        let mut first_uuid = None;
        // 已落盘的条目数：第 `landed` 条失败时，它之前的那 `landed` 条已经在磁盘上。
        for (landed, entry) in entries.into_iter().enumerate() {
            // 修订仲裁与幂等判定由本层负责，转录层的对应参数恒不传。
            let receipt = transcript
                .append_entry(session_id, entry, None, None)
                .await
                .map_err(|error| PersistFailure {
                    error: map_write_error(error),
                    landed,
                })?;
            first_uuid.get_or_insert(receipt.uuid);
        }
        Ok(first_uuid)
    }

    /// 追加的写入计划：补全后整体追加。插入到末尾复用本计划，但那不是追加，
    /// 由 `notify_created` 决定是否为新消息发布 `message/created`。
    fn plan_append(
        &self,
        entry: &SessionEntry,
        mut messages: Vec<Message>,
        notify_created: bool,
    ) -> Result<WritePlan, String> {
        validate(&messages)?;
        let (_, now) = self.now();
        self.complete(&mut messages, entry.log.view(), &now);
        let receipt_uuid = messages.first().map(|message| message.uuid.clone());
        let created = if notify_created {
            messages
                .iter()
                .map(|message| MessageCreatedPayload {
                    session_id: entry.context.session_id.clone(),
                    message_id: message.id.clone(),
                    uuid: message.uuid.clone(),
                    message: message.clone(),
                })
                .collect()
        } else {
            Vec::new()
        };
        // `is_persist == false` 的消息只留在内存视图里，不写转录。
        let persisted: Vec<Message> = messages
            .iter()
            .filter(|message| message.is_persist)
            .cloned()
            .collect();
        let entries = persisted
            .iter()
            .map(|message| message_input(message, &entry.context.cwd))
            .collect();
        Ok(WritePlan {
            entries,
            op: Op::Append(messages),
            receipt_uuid,
            edit_point: None,
            persisted,
            created,
            removed: Vec::new(),
        })
    }

    /// 替换 `[start, end]` 的写入计划：边界锚在 `start` 的前一条上，新消息之后重写 `view[end+1..]`。
    fn plan_replace(
        &self,
        entry: &SessionEntry,
        range: MessageRange,
        mut messages: Vec<Message>,
    ) -> Result<WritePlan, ReplaceMessageError> {
        let view = entry.log.view();
        let (start, end) =
            locate_range(&entry.log, &range).ok_or(ReplaceMessageError::InvalidRange(range))?;
        validate(&messages).map_err(ReplaceMessageError::InvalidMessage)?;
        let (_, now) = self.now();
        self.complete(&mut messages, view, &now);
        let rewritten = self.rewrite(&view[end + 1..]);
        let (entries, persisted, receipt_uuid) = edit_entries(
            &entry.context.cwd,
            &now,
            anchor_at(view, start, entry.init_uuid.as_deref()),
            &messages,
            &rewritten,
        );
        let rewritten_uuids = uuids_of(&rewritten);
        Ok(WritePlan {
            entries,
            op: Op::Replace {
                start,
                end,
                with: messages,
                rewritten: rewritten_uuids,
            },
            receipt_uuid,
            edit_point: Some(start),
            persisted,
            created: Vec::new(),
            removed: Vec::new(),
        })
    }

    /// 插入到锚点之前的写入计划：边界锚在锚点的前一条上，新消息之后重写 `view[at..]`；
    /// 没有锚点或插入点是末尾时等同追加。
    fn plan_insert(
        &self,
        entry: &SessionEntry,
        before_message_id: Option<MessageId>,
        messages: Vec<Message>,
    ) -> Result<WritePlan, InsertMessageError> {
        let view = entry.log.view();
        let at = match before_message_id {
            None => view.len(),
            Some(before) => entry
                .log
                .position(&before)
                .ok_or(InsertMessageError::AnchorNotFound(before))?,
        };
        if at == view.len() {
            return self
                .plan_append(entry, messages, false)
                .map_err(InsertMessageError::InvalidMessage);
        }
        validate(&messages).map_err(InsertMessageError::InvalidMessage)?;
        let (_, now) = self.now();
        let mut messages = messages;
        self.complete(&mut messages, view, &now);
        let rewritten = self.rewrite(&view[at..]);
        let (entries, persisted, receipt_uuid) = edit_entries(
            &entry.context.cwd,
            &now,
            anchor_at(view, at, entry.init_uuid.as_deref()),
            &messages,
            &rewritten,
        );
        let rewritten_uuids = uuids_of(&rewritten);
        Ok(WritePlan {
            entries,
            op: Op::Insert {
                at,
                messages,
                rewritten: rewritten_uuids,
            },
            receipt_uuid,
            edit_point: Some(at),
            persisted,
            created: Vec::new(),
            removed: Vec::new(),
        })
    }

    /// 删除 `[start, end]` 的写入计划：边界锚在 `start` 的前一条上，之后重写 `view[end+1..]`。
    fn plan_delete(
        &self,
        entry: &SessionEntry,
        range: MessageRange,
    ) -> Result<WritePlan, DeleteMessageError> {
        let view = entry.log.view();
        let (start, end) =
            locate_range(&entry.log, &range).ok_or(DeleteMessageError::InvalidRange(range))?;
        let (_, now) = self.now();
        let rewritten = self.rewrite(&view[end + 1..]);
        let (entries, persisted, receipt_uuid) = edit_entries(
            &entry.context.cwd,
            &now,
            anchor_at(view, start, entry.init_uuid.as_deref()),
            &[],
            &rewritten,
        );
        let rewritten_uuids = uuids_of(&rewritten);
        let removed = view[start..=end]
            .iter()
            .map(|message| removed_payload(entry, message))
            .collect();
        Ok(WritePlan {
            entries,
            op: Op::Delete {
                start,
                end,
                rewritten: rewritten_uuids,
            },
            receipt_uuid,
            edit_point: Some(start),
            persisted,
            created: Vec::new(),
            removed,
        })
    }

    /// 回退的写入计划：只写一条边界，锚在锚点消息的前一条上（锚点为首条时锚在 init 条目上，没有 init 时无锚）。
    fn plan_rewind(
        &self,
        entry: &SessionEntry,
        message_id: MessageId,
    ) -> Result<WritePlan, RewindMessageError> {
        let view = entry.log.view();
        let keep = entry
            .log
            .position(&message_id)
            .ok_or(RewindMessageError::AnchorNotFound(message_id))?;
        let (_, now) = self.now();
        let (entries, persisted, receipt_uuid) = edit_entries(
            &entry.context.cwd,
            &now,
            anchor_at(view, keep, entry.init_uuid.as_deref()),
            &[],
            &[],
        );
        let removed = view[keep..]
            .iter()
            .map(|message| removed_payload(entry, message))
            .collect();
        Ok(WritePlan {
            entries,
            op: Op::Rewind { keep },
            receipt_uuid,
            edit_point: Some(keep),
            persisted,
            created: Vec::new(),
            removed,
        })
    }

    /// 补全调用方给出的消息：空 `id` 按位置分配 `msg-{写入前视图长度 + 序号}`（跳过视图里已有的
    /// ID），空 `uuid` 取随机数，空 `timestamp` 取 `now`。
    fn complete(&self, messages: &mut [Message], view: &[Message], now: &str) {
        let mut taken: HashSet<String> = view.iter().map(|message| message.id.0.clone()).collect();
        let mut next = view.len() + 1;
        for message in messages {
            if message.id.0.is_empty() {
                message.id = MessageId(loop {
                    let candidate = format!("msg-{next}");
                    next += 1;
                    if taken.insert(candidate.clone()) {
                        break candidate;
                    }
                });
            } else {
                taken.insert(message.id.0.clone());
            }
            if message.uuid.is_empty() {
                message.uuid = self.fresh_uuid();
            }
            if message.timestamp.is_empty() {
                message.timestamp = now.to_owned();
            }
        }
    }

    /// 把消息重写到转录链的新节点上：保留 `id`、`timestamp` 等其余字段，换新 uuid。
    fn rewrite(&self, messages: &[Message]) -> Vec<Message> {
        messages
            .iter()
            .cloned()
            .map(|mut message| {
                message.uuid = self.fresh_uuid();
                message
            })
            .collect()
    }

    /// 新的随机 uuid，形如 UUID 的 128 位随机数。
    fn fresh_uuid(&self) -> String {
        Uuid::from_u128((self.inner.random)()).to_string()
    }

    /// 读锁内读取已登记会话的条目：锁中毒 → `Internal`，会话未登记 → `SessionNotFound`。
    pub(super) fn read_entry<R>(
        &self,
        session_id: &SessionId,
        read: impl FnOnce(&SessionEntry) -> R,
    ) -> Result<R, MessageWriteError> {
        let registry = self
            .inner
            .registry
            .read()
            .map_err(|_| registry_poisoned_write())?;
        let entry = registry
            .get(session_id)
            .ok_or(MessageWriteError::SessionNotFound)?;
        Ok(read(entry))
    }

    /// 写锁内更新仍由 `write_lock` 串行化的那个会话的条目：会话未登记，或已被销毁后以同一 ID
    /// 重新登记（换了一把写锁）→ `SessionNotFound`。
    pub(super) fn update_locked_entry<R>(
        &self,
        session_id: &SessionId,
        write_lock: &Arc<Mutex<()>>,
        update: impl FnOnce(&mut SessionEntry) -> R,
    ) -> Result<R, MessageWriteError> {
        let mut registry = self
            .inner
            .registry
            .write()
            .map_err(|_| registry_poisoned_write())?;
        let entry = registry
            .get_mut(session_id)
            .ok_or(MessageWriteError::SessionNotFound)?;
        if !is_locked(entry, write_lock) {
            return Err(MessageWriteError::SessionNotFound);
        }
        Ok(update(entry))
    }
}

/// 构造回退边界条目（`type=system`、`subtype=revert_boundary`）：`anchor` 指向编辑点的前一条消息，
/// 为 `None` 时边界开启新链；`uuid` 留空由转录层分配。
pub(crate) fn boundary_entry(cwd: &Path, anchor: Option<RevertAnchor>, now: &str) -> EntryInput {
    EntryInput::RevertBoundary(RevertBoundaryInput {
        chain: chain_input(None, now, cwd),
        anchor,
    })
}

/// 编辑写入的条目序列：回退边界 → 新消息 → 重写的后缀。回执 uuid 取首条写入消息的 uuid，
/// 没有写入消息时为 `None`。`is_persist == false` 的消息不写转录，但仍在内存视图里。
fn edit_entries(
    cwd: &Path,
    now: &str,
    anchor: Option<RevertAnchor>,
    new: &[Message],
    rewritten: &[Message],
) -> (Vec<EntryInput>, Vec<Message>, Option<String>) {
    let persisted: Vec<Message> = new
        .iter()
        .chain(rewritten)
        .filter(|message| message.is_persist)
        .cloned()
        .collect();
    let mut entries = Vec::with_capacity(1 + persisted.len());
    entries.push(boundary_entry(cwd, anchor, now));
    entries.extend(persisted.iter().map(|message| message_input(message, cwd)));
    let receipt_uuid = new
        .first()
        .or(rewritten.first())
        .map(|message| message.uuid.clone());
    (entries, persisted, receipt_uuid)
}

/// 把 `Message` 编码为转录消息条目。
fn message_input(message: &Message, cwd: &Path) -> EntryInput {
    EntryInput::TranscriptMessage(Box::new(message_entry(message, cwd)))
}

/// 编辑点 `at` 的前一条消息作为边界锚点；编辑点为首条时锚在 init 条目上，没有 init 可锚时
/// 无锚（边界开启新链）。前一条消息不持久化时继续向前找：锚必须是转录里真实存在的条目。
fn anchor_at(view: &[Message], at: usize, init_uuid: Option<&str>) -> Option<RevertAnchor> {
    view[..at]
        .iter()
        .rev()
        .find(|message| message.is_persist)
        .map(|message| RevertAnchor::Uuid(message.uuid.clone()))
        .or_else(|| init_anchor(init_uuid))
}

/// 锚在会话的 init 条目上：从首条消息起截断的边界（首条编辑、重置）都挂在它上面，init 因此
/// 保持可达；没有 init 可锚（外部转录、禁用持久化）时为 `None`，边界开启新链。
pub(super) fn init_anchor(init_uuid: Option<&str>) -> Option<RevertAnchor> {
    init_uuid.map(|uuid| RevertAnchor::Uuid(uuid.to_owned()))
}

/// 定位闭区间 `[range.start, range.end]`：两端都要在当前视图里，且起点不晚于终点。
///
/// 同一条消息可能占连续多行（一次模型回复的每个内容块各一行、共用消息标识），所以终点取它
/// 最后一次出现的位置：按标识删掉一条消息时，它的每一行都要一起删掉。
fn locate_range(log: &MessageLog, range: &MessageRange) -> Option<(usize, usize)> {
    let start = log.position(&range.start)?;
    let end = log.last_position(&range.end)?;
    (start <= end).then_some((start, end))
}

/// 会话是否正是 `write_lock` 串行化的那个（写锁随条目一起创建，重新登记就会换一把）。
/// `dispose` 从注册表移除条目前也用它核对身份。
pub(super) fn is_locked(entry: &SessionEntry, write_lock: &Arc<Mutex<()>>) -> bool {
    Arc::ptr_eq(&entry.write_lock, write_lock)
}

/// 取到会话写锁后的重新查表（写路径第 ③ 步）：条目仍是 `write_lock` 串行化的那个会话——它可能
/// 已被销毁，甚至以同一 ID 重新登记，那是另一个会话、另一把写锁——且未进入销毁流程；已进入
/// 销毁流程的会话不再接受写入。否则 `SessionNotFound`。
pub(super) fn live_entry<'a>(
    entry: &'a SessionEntry,
    write_lock: &Arc<Mutex<()>>,
) -> Result<&'a SessionEntry, MessageWriteError> {
    (is_locked(entry, write_lock) && !entry.disposed)
        .then_some(entry)
        .ok_or(MessageWriteError::SessionNotFound)
}

/// 写路径第 ① 步取的值：会话的写锁与持久化开关。会话已进入销毁流程 → `SessionNotFound`，
/// 不等锁：此时 dispose 持有写锁在 flush 转录，等到锁时条目早已移除。
pub(super) fn lock_target(
    entry: &SessionEntry,
) -> Result<(Arc<Mutex<()>>, bool), MessageWriteError> {
    (!entry.disposed)
        .then(|| (entry.write_lock.clone(), entry.disable_persistence))
        .ok_or(MessageWriteError::SessionNotFound)
}

/// 修订仲裁：`expected` 与当前修订不一致 → `StaleRevision`。
fn check_revision(
    current: u64,
    expected: Option<&MessageRevision>,
) -> Result<(), MessageWriteError> {
    if let Some(expected) = expected
        && expected != &revision_id(current)
    {
        return Err(MessageWriteError::StaleRevision {
            expected: expected.clone(),
            actual: revision_id(current),
        });
    }
    Ok(())
}

/// 消息校验：会话类消息必须有内容。
fn validate(messages: &[Message]) -> Result<(), String> {
    for message in messages {
        if message.kind == MessageKind::Conversation && message.content.is_empty() {
            return Err("empty content".to_owned());
        }
    }
    Ok(())
}

/// 指定修订不是已到达的修订：不是十进制修订号，或大于当前修订。
fn unknown_revision(revision: &MessageRevision) -> SessionError {
    SessionError::InvalidInput(format!(
        "unknown message revision: {}",
        revision.revision_id
    ))
}

/// 各消息的 uuid，按顺序。
fn uuids_of(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .map(|message| message.uuid.clone())
        .collect()
}
