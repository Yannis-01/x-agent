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
//!   `message/removed`；消息接口（HTTP）也不返回它。消息本身仍按 `is_persist` 落盘、仍在视图里，
//!   上下文组装请求时照常读取它。静音标记随条目落盘（条目顶层 `isMute`），重启恢复后仍然静音。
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

use context_management_contracts::session::MessageExt;
use std::path::Path;
use std::sync::Arc;

use context_management_contracts::session::session_revert::events::{
    MessageRemovedPayload, RemovedMessageInfo,
};
use context_management_contracts::session::{
    AppendMessageError, ConfirmedMessageError, DeleteMessageError, InsertMessageError, Message,
    MessageCreatedPayload, MessageId, MessageRange, MessageRevision, MessageView,
    MessageWriteError, ReplaceMessageError, RewindMessageError, SessionError,
};
use context_management_contracts::transcript::transcript::{
    AppendReceipt, ConfirmedRead, EntryInput, OperationId, OperationKind, ReadOptions, ReadParams,
    ReadRange, TranscriptTarget,
};
use core_contracts::SessionId;
use serde_json::Value;
use tokio::sync::Mutex;
use uuid::Uuid;

use super::codec::{entry_metadata_field, message_entry, op_entry};
use super::ids::generate_message_id;
use super::message_log::{MessageLog, Op, revision_id, revision_number};
use super::registry::SessionEntry;
use super::session::{Session, map_write_error, registry_poisoned_write};
use crate::codeagent::transcript::{entry_value, with_entry_envelope};

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session";
const CONFIRMED_MESSAGE_DIGEST: &str = "codeagentConfirmedMessageDigest";

/// 一次消息写入算好的内容。
///
/// v2 起编辑（替换/插入/删除/回退）只写一条 `type=operation` 条目，因此 `entries` 至多一条；
/// 追加仍按消息逐条写入。
struct WritePlan {
    /// 要持久化的条目，按写入顺序。
    entries: Vec<EntryInput>,
    /// 持久化成功后应用到消息日志的操作。
    op: Op,
    /// 回执用的 uuid：首条新消息的 uuid；纯编辑（无新消息）时为 `None`，回执取 op 条目的 uuid。
    receipt_uuid: Option<String>,
    /// 本次会写入转录的消息（追加=全部；编辑=op 内联的持久化新消息）；失败时用它对齐内存视图。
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
        message_id: message.head().id.clone(),
        info: Some(RemovedMessageInfo {
            uuid: message.head().uuid.clone(),
            message: message.clone(),
        }),
    }
}

/// 从原写入计划中取出已确认落盘的消息；v2 的编辑条目只有一条，部分落盘只可能发生在追加。
fn committed_messages(op: &Op, landed: usize, persisted: &[Message]) -> Vec<Message> {
    match op {
        Op::Append(_) => persisted.iter().take(landed).cloned().collect(),
        Op::Replace { .. } | Op::Insert { .. } | Op::Delete { .. } | Op::Rewind { .. } => {
            Vec::new()
        }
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

    pub(super) async fn confirmed_messages(
        &self,
        session_id: &SessionId,
        confirmed: ConfirmedRead,
    ) -> Result<Vec<Message>, ConfirmedMessageError> {
        let records = self
            .inner
            .transcript
            .api
            .read_events(
                &TranscriptTarget::Session(session_id.clone()),
                &ReadParams {
                    opts: ReadOptions {
                        confirmed: Some(confirmed),
                        ..ReadOptions::default()
                    },
                    ..ReadParams::default()
                },
            )
            .await
            .map_err(|_| ConfirmedMessageError::NotReady)?;
        let (log, dropped) = super::lifecycle::replay_records(&records, session_id);
        if dropped != 0 {
            return Err(ConfirmedMessageError::NotReady);
        }
        Ok(log.view().to_vec())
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

    /// Commits one durable message under the same lock as other message changes.
    pub(super) async fn append_confirmed_message(
        &self,
        session_id: SessionId,
        mut message: Message,
        operation_id: OperationId,
        request_digest: String,
    ) -> Result<AppendReceipt, ConfirmedMessageError> {
        use ConfirmedMessageError::{InvalidInput, NotReady, OperationConflict, Write};

        if !message.head().is_persist
            || operation_id.is_empty()
            || operation_id.trim() != operation_id
            || operation_id.chars().any(char::is_control)
            || request_digest.len() != 64
            || !request_digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(InvalidInput);
        }
        let (write_lock, disable_persistence) = self
            .read_entry(&session_id, lock_target)
            .map_err(Write)?
            .map_err(Write)?;
        if disable_persistence {
            return Err(NotReady);
        }
        let _serialized = write_lock.lock().await;
        // Generate a UUID for this attempt. If the operation already exists the
        // transcript returns the original UUID and no new projection is needed.
        let uuid = self.fresh_uuid();
        let head = message.head_mut();
        head.uuid.clone_from(&uuid);
        head.meta.insert(
            CONFIRMED_MESSAGE_DIGEST.to_owned(),
            Value::String(request_digest.clone()),
        );
        let mut plan = self
            .read_entry(&session_id, |entry| {
                live_entry(entry, &write_lock).map_err(Write)?;
                self.plan_append(entry, vec![message], true)
                    .map_err(|_| InvalidInput)
            })
            .map_err(Write)??;
        let input = plan.entries.pop().ok_or(InvalidInput)?;
        let transcript = &self.inner.transcript.api;
        let receipt = transcript
            .append_entry(&session_id, input, None, Some(operation_id.clone()))
            .await
            .map_err(|error| Write(map_write_error(error)))?;
        if receipt.uuid != uuid {
            let existing = transcript
                .read_events(
                    &TranscriptTarget::Session(session_id.clone()),
                    &ReadParams {
                        range: ReadRange {
                            from: receipt.revision,
                            to: Some(receipt.revision),
                            limit: None,
                        },
                        opts: ReadOptions {
                            keep_dead_branches: true,
                            ..ReadOptions::default()
                        },
                        ..ReadParams::default()
                    },
                )
                .await
                .map_err(|error| Write(map_write_error(error)))?;
            let [record] = existing.as_slice() else {
                return Err(NotReady);
            };
            if record.operation_id.as_deref() != Some(operation_id.as_str())
                || entry_metadata_field(&record.entry, CONFIRMED_MESSAGE_DIGEST)
                    .and_then(Value::as_str)
                    != Some(request_digest.as_str())
            {
                return Err(OperationConflict);
            }
            return Ok(receipt);
        }

        self.update_locked_entry(&session_id, &write_lock, |entry| entry.log.apply(plan.op))
            .map_err(Write)?;
        for payload in plan.created {
            if !payload.message.head().is_mute {
                self.inner.events.message_created(payload);
            }
        }
        Ok(receipt)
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
            |entry| self.plan_rewind(entry, Some(message_id)),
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
                        if committed.is_empty() {
                            entry.log.revision()
                        } else {
                            entry.log.apply(Op::Append(committed))
                        }
                    });
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = session_id.as_str(),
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
            if payload.message.head().is_mute {
                continue;
            }
            self.inner.events.message_created(payload);
        }
        for payload in removed {
            if payload
                .info
                .as_ref()
                .is_some_and(|info| info.message.head().is_mute)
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
        self.complete(&mut messages, &now);
        let receipt_uuid = messages.first().map(|message| message.head().uuid.clone());
        let created = if notify_created {
            messages
                .iter()
                .map(|message| MessageCreatedPayload {
                    session_id: entry.context.session_id.clone(),
                    message_id: message.head().id.clone(),
                    uuid: message.head().uuid.clone(),
                    message: message.clone(),
                })
                .collect()
        } else {
            Vec::new()
        };
        // `is_persist == false` 的消息只留在内存视图里，不写转录。
        let persisted: Vec<Message> = messages
            .iter()
            .filter(|message| message.head().is_persist)
            .cloned()
            .collect();
        let entries = persisted
            .iter()
            .map(|message| message_input(message, entry.workspace_cwd()))
            .collect();
        Ok(WritePlan {
            entries,
            op: Op::Append(messages),
            receipt_uuid,
            persisted,
            created,
            removed: Vec::new(),
        })
    }

    /// 替换 `[start, end]` 的写入计划：写一条 `subtype=replace` 的操作条目，`with` 是持久化的新消息。
    ///
    /// 区间内没有持久化消息时，退化为「在区间之后第一条持久化消息之前插入」；两者都没有时
    /// 只改内存视图，不写转录。
    ///
    /// 替换的新消息**全部非持久化**时（视图投影：只改内存、重启后按转录重建得到原文），即使
    /// 区间内有持久化消息也不写操作条目——否则重放会把这段从可见历史里删掉。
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
        let cwd = entry.workspace_cwd().to_path_buf();
        self.complete(&mut messages, &now);
        let inline = inline_entries(&messages, &cwd, &entry.context.session_id);
        // 压缩的写入序列固定是 [compact 边界, 摘要]：带 CompactBoundary 的替换记为 `compact` op，
        // 供 `post_compact_only` / `keep_pre_compact` 使用；其余替换记为 `replace`。
        let is_compact = messages
            .iter()
            .any(|message| matches!(message, Message::CompactBoundary(_)));
        let kind = if is_compact {
            OperationKind::Compact
        } else {
            OperationKind::Replace
        };
        // 视图投影：替换后的消息全部不落盘时，操作条目本身也不需要落盘。此条只对非空替换
        // 生效——空替换表示删除区间，仍要写操作条目。
        let view_only =
            !messages.is_empty() && messages.iter().all(|message| !message.head().is_persist);
        let entries = match persisted_bounds(view, start, end) {
            _ if view_only => Vec::new(),
            Some((from, to)) => vec![op_entry(
                kind,
                Some(from),
                Some(to),
                None,
                inline,
                &cwd,
                &now,
            )],
            None if !inline.is_empty() => vec![op_entry(
                OperationKind::Insert,
                None,
                None,
                next_persisted(view, end + 1),
                inline,
                &cwd,
                &now,
            )],
            None => Vec::new(),
        };
        let receipt_uuid = messages
            .iter()
            .find(|message| message.head().is_persist)
            .map(|message| message.head().uuid.clone());
        Ok(WritePlan {
            entries,
            op: Op::Replace {
                start,
                end,
                with: messages,
            },
            receipt_uuid,
            persisted: Vec::new(),
            created: Vec::new(),
            removed: Vec::new(),
        })
    }

    /// 插入到锚点之前的写入计划：写一条 `subtype=insert` 的操作条目，`anchor` 是锚点处第一条持久化消息
    /// （末尾为空，表示追加）；没有持久化新消息时只改内存视图。
    fn plan_insert(
        &self,
        entry: &SessionEntry,
        before_message_id: Option<MessageId>,
        mut messages: Vec<Message>,
    ) -> Result<WritePlan, InsertMessageError> {
        let view = entry.log.view();
        let at = match before_message_id {
            None => view.len(),
            Some(before) => entry
                .log
                .position(&before)
                .ok_or(InsertMessageError::AnchorNotFound(before))?,
        };
        validate(&messages).map_err(InsertMessageError::InvalidMessage)?;
        let (_, now) = self.now();
        let cwd = entry.workspace_cwd().to_path_buf();
        self.complete(&mut messages, &now);
        let inline = inline_entries(&messages, &cwd, &entry.context.session_id);
        let entries = if inline.is_empty() {
            Vec::new()
        } else {
            vec![op_entry(
                OperationKind::Insert,
                None,
                None,
                next_persisted(view, at),
                inline,
                &cwd,
                &now,
            )]
        };
        let receipt_uuid = messages
            .iter()
            .find(|message| message.head().is_persist)
            .map(|message| message.head().uuid.clone());
        Ok(WritePlan {
            entries,
            op: Op::Insert { at, messages },
            receipt_uuid,
            persisted: Vec::new(),
            created: Vec::new(),
            removed: Vec::new(),
        })
    }

    /// 删除 `[start, end]` 的写入计划：写一条 `subtype=delete` 的操作条目；区间内没有持久化消息时不写转录。
    fn plan_delete(
        &self,
        entry: &SessionEntry,
        range: MessageRange,
    ) -> Result<WritePlan, DeleteMessageError> {
        let view = entry.log.view();
        let (start, end) =
            locate_range(&entry.log, &range).ok_or(DeleteMessageError::InvalidRange(range))?;
        let (_, now) = self.now();
        let cwd = entry.workspace_cwd().to_path_buf();
        let entries = match persisted_bounds(view, start, end) {
            Some((from, to)) => vec![op_entry(
                OperationKind::Delete,
                Some(from),
                Some(to),
                None,
                Vec::new(),
                &cwd,
                &now,
            )],
            None => Vec::new(),
        };
        let removed = view[start..=end]
            .iter()
            .map(|message| removed_payload(entry, message))
            .collect();
        Ok(WritePlan {
            entries,
            op: Op::Delete { start, end },
            receipt_uuid: None,
            persisted: Vec::new(),
            created: Vec::new(),
            removed,
        })
    }

    /// 回退的写入计划：写一条 `subtype=rewind` 的操作条目，`anchor` 是锚点处第一条持久化消息；锚点及其之后
    /// 没有持久化消息时不写转录。锚点为 `None` 表示清空视图（`reset_messages`）。
    fn plan_rewind(
        &self,
        entry: &SessionEntry,
        message_id: Option<MessageId>,
    ) -> Result<WritePlan, RewindMessageError> {
        let view = entry.log.view();
        let keep = match &message_id {
            None => 0,
            Some(message_id) => entry
                .log
                .position(message_id)
                .ok_or(RewindMessageError::AnchorNotFound(message_id.clone()))?,
        };
        let (_, now) = self.now();
        let cwd = entry.workspace_cwd().to_path_buf();
        let entries = match &message_id {
            None => vec![op_entry(
                OperationKind::Rewind,
                None,
                None,
                None,
                Vec::new(),
                &cwd,
                &now,
            )],
            Some(_) => match next_persisted(view, keep) {
                Some(anchor) => vec![op_entry(
                    OperationKind::Rewind,
                    None,
                    None,
                    Some(anchor),
                    Vec::new(),
                    &cwd,
                    &now,
                )],
                None => Vec::new(),
            },
        };
        let removed = view[keep..]
            .iter()
            .map(|message| removed_payload(entry, message))
            .collect();
        Ok(WritePlan {
            entries,
            op: Op::Rewind { keep },
            receipt_uuid: None,
            persisted: Vec::new(),
            created: Vec::new(),
            removed,
        })
    }

    /// 补全调用方给出的消息：空 `id` 分配新的 UUID v4，空 `uuid` 取随机数，空 `timestamp` 取
    /// `now`。调用方显式给出的 `id` 原样保留。
    fn complete(&self, messages: &mut [Message], now: &str) {
        for message in messages {
            let head = message.head_mut();
            if head.id.0.is_empty() {
                head.id = generate_message_id((self.inner.random)());
            }
            if head.uuid.is_empty() {
                head.uuid = self.fresh_uuid();
            }
            if head.timestamp.is_empty() {
                head.timestamp = now.to_owned();
            }
        }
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

/// 把 `Message` 编码为转录消息条目。
fn message_input(message: &Message, cwd: &Path) -> EntryInput {
    EntryInput::TranscriptMessage(Box::new(message_entry(message, cwd)))
}

/// op 载荷里的内联消息：只编码要落盘的新消息，`is_persist == false` 的不写。
///
/// 内联消息与直接追加走同一条编码（含会话归属），重放时与独立条目同形。
fn inline_entries(messages: &[Message], cwd: &Path, session_id: &SessionId) -> Vec<Value> {
    messages
        .iter()
        .filter(|message| message.head().is_persist)
        .map(|message| with_entry_envelope(session_id, entry_value(message_input(message, cwd))))
        .collect()
}

/// 视图 `[start, end]` 内第一条与最后一条持久化消息的 uuid；区间里没有持久化消息时为 `None`。
fn persisted_bounds(view: &[Message], start: usize, end: usize) -> Option<(String, String)> {
    let from = view[start..=end].iter().find_map(anchor_uuid)?;
    let to = view[start..=end].iter().rev().find_map(anchor_uuid)?;
    Some((from, to))
}

/// `from` 起第一条持久化消息的 uuid；没有时为 `None`（盘上表示「追加到末尾」）。
fn next_persisted(view: &[Message], from: usize) -> Option<String> {
    view[from..].iter().find_map(anchor_uuid)
}

/// 编辑锚点指向的消息 uuid：持久化消息用自身，视图投影副本用元数据里记录的原消息 uuid。
///
/// 投影把旧工具结果换成 `is_persist == false` 的副本（不写替换操作、原文留在转录里），副本在
/// [`context_management_contracts::ORIGINAL_UUID_META`] 里记住原条目 uuid。锚点解析到这里时
/// 还原成原条目，删除/回退/插入才能真正作用在持久化历史上，而不是被跳过后留下可重放的原文。
fn anchor_uuid(message: &Message) -> Option<String> {
    let head = message.head();
    if head.is_persist {
        return Some(head.uuid.clone());
    }
    head.meta
        .get(context_management_contracts::ORIGINAL_UUID_META)
        .and_then(Value::as_str)
        .map(str::to_owned)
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
        let is_conversation = matches!(
            message,
            Message::System(_) | Message::User(_) | Message::Assistant(_) | Message::Tool(_)
        );
        if is_conversation && message.blocks().is_empty() {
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
