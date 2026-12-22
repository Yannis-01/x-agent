//! 消息箱层：每 `(发送者, 收件人)` 一个 JSONL 分片。
//!
//! 分片路径是 `{root}/<team>/mailbox/<recipient>/<sender>.jsonl`，由
//! [`TeamPaths::shard_path`] 统一拼出（三个名字段都在那里过同一道断言）。`seq` 按"已有最大
//! 序号 + 1"生成、不在分片之外加锁，前提是**同一个 `(recipient, sender)` 没有并发 `append`**
//! ——这是协调器的约束，本层不提供跨进程锁：单写者是调用方的承诺，不是本层的探测能力。
//!
//! # 单写者由工具的独占执行保证
//!
//! 协调器的投递入口是 `SendMessage` 工具，它声明 [`ToolExecutionMode::Exclusive`]，因此
//! `AgentTeam::send_message` 的两次并发调用不会被运行时同时放行：`seq` 的"读最大号 → 写
//! 下一个号"之间没有别的写者。本层不做去重，也无法察觉别人手工写下的重复序号——保持分片单写
//! 是**执行模式**的责任，改回并行执行就会让两个投递拿到同一个 `seq`。
//!
//! [`ToolExecutionMode::Exclusive`]: tool_execution_contracts::ToolExecutionMode::Exclusive
//!
//! # 三层上游各管一件事
//!
//! - **目录**：`FileSystemService::list_dir` 枚举收件人目录下的分片；建目录走
//!   `TeamPaths::ensure_mailbox_dir`（`std::fs` 的第二个允许点）。
//! - **分片**：`StorageService::{append_jsonl, read_jsonl}` 负责落盘与按记录偏移读取。
//! - **游标**：`SessionMetaService` 的 `(plugin_name = "codeagent.team", name = "mailbox_cursor")`
//!   项保存 [`MailboxCursor`]。游标按**收件人会话**存，不落邮箱目录：它是"读到哪儿"的读者
//!   状态，不是消息本身。
//!
//! # 读取范围与已知边界
//!
//! 契约的 `read_jsonl` 只能从记录偏移**向前**读（没有反向读，也没有记录总数），因此本层每次
//! 按 `SHARD_RECORDS` 条的上限读分片头部：超过这个量的分片，更靠后的消息既不会被 `pending`
//! 返回，也不会参与 `seq` 计算。这个上限之所以"够用"，依赖单写者模型下 **`seq` 与记录位置
//! 一一对应**（第 n 条记录的 `seq` 是 n 顺延）：要警惕的失败模式正是一条记录带着**比它在文件里
//! 的位置更大的 `seq`**（例如别人手工搬运过的分片），那会让"记录位置"与"序号"脱钩，游标出现
//! 空洞。团队邮箱是会话期的短队列，`limit` 之上再留四千条余量；真要做无界邮箱得先给存储契约
//! 补反向读。
//!
//! # 损坏的两级处理
//!
//! - **单个分片**读不出来（整行不是合法 JSON、读写失败）时跳过并记一次 WARN，其余分片照常合并：
//!   一个成员的邮箱坏了不该让整个收件人读不到消息。
//! - **记录形状不对**（是合法 JSON 但不是 [`MailboxEntry`]）时只跳过那一条并记一次 WARN：这类
//!   记录仍可能落在 `seq` 的空洞里，谈不上"整个分片不可信"，丢掉它比谎报整份邮箱坏掉更合适。
//! - **所有分片都读不出来**时返回 [`AgentTeamError::MailboxRead`]：此时返回空列表等于
//!   谎报"没有消息"，收件人会永远看不到别人的投递，坏消息必须浮出水面。
//! - **目录本身列不出来**同样返回 `MailboxRead`，绝不返回空列表。只有 `NotFound`（邮箱还没建）
//!   读作空列表；`NotDirectory`（路径存在但不是目录）是配置错误，按 `MailboxRead` 报出
//!   （裁决 56）。
//!
//! # 错误文案
//!
//! fs、storage 与 session-meta 的失败都压成**固定句子**（可选附稳定错误码）：上游的 `Display`
//! 会带本机路径或上游自由文本，而错误对象会进入工具载荷与日志。session-meta 的失败既不进
//! `detail`，也不进日志属性——`MetaError` 的原文可能含路径，日志只记错误**类别**
//! （`meta_kind`，如 `persist`/`not_active`，裁决 58）。

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use agent_team_contracts::AgentTeamError;
use agent_team_contracts::team::{MailboxCursor, MailboxEntry, SenderCursor, StructuredMessage};
use chrono::{DateTime, Utc};
use context_management_contracts::session::service::SessionMetaService;
use context_management_contracts::session::session_meta::{MetaError, SetSessionMetaParams};
use core_contracts::{CancellationToken, SessionId};
use fs_contracts::{FileSystemService, FsEntryType, FsError, FsErrorCode, FsTarget};
use storage_contracts::services::StorageService;
use storage_contracts::storage::StorageError;
use subagent_contracts::BoxFuture;
use uuid::Uuid;

use super::types::{SHARD_EXTENSION, TeamPaths, is_single_segment};

/// 邮箱游标在 session-meta 里的写入方插件名。
const CURSOR_PLUGIN: &str = "codeagent.team";
/// 邮箱游标在 session-meta 里的字段名。
const CURSOR_NAME: &str = "mailbox_cursor";
/// 单个分片一次读取的记录数上限；理由见模块文档的"读取范围与已知边界"。
const SHARD_RECORDS: usize = 4_096;
/// 游标读取失败的固定说明（不含上游原文，见模块文档的"错误文案"）。
const CURSOR_UNREADABLE: &str = "the mailbox cursor could not be read";
/// 游标写入失败的固定说明（不含上游原文，见模块文档的"错误文案"）。
const CURSOR_UNWRITABLE: &str = "the mailbox cursor could not be written";

/// 消息箱端口：投递、读未读、推进已读位置。
///
/// 三个方法都按"团队名 + 收件人名"定位邮箱；`append` 再按发送者分片，`pending` 与 `mark_read`
/// 按收件人**会话**读游标。收件人是否在册、调用方是否有权投递都由协调器校验，本层只管持久化。
pub trait Mailbox: Send + Sync {
    /// 往 `(sender, recipient)` 分片追加一条消息，返回分配的 `seq`。
    ///
    /// `seq` 在该分片内单调递增；`message_id` 与 `timestamp` 由本层生成。
    ///
    /// # 错误
    ///
    /// 建目录、读分片或写入失败都返回 [`AgentTeamError::MailboxWriteFailed`]：消息没有
    /// 落盘，由调用方决定是否重发。
    fn append<'a>(
        &'a self,
        team_name: &'a str,
        recipient: &'a str,
        sender: &'a str,
        entry: NewMailboxEntry,
    ) -> BoxFuture<'a, Result<u64, AgentTeamError>>;

    /// 列出收件人邮箱里尚未读过的消息，按 `(timestamp, sender, seq)` 归并、最多 `limit` 条。
    ///
    /// 已读位置来自 `recipient_session` 的游标；没有游标表示一条都没读过。邮箱目录还不存在时
    /// 返回空列表（不是错误）。
    ///
    /// # 错误
    ///
    /// 目录列不出来、游标读不出来，或**所有**分片都读不出来时返回
    /// [`AgentTeamError::MailboxRead`]；游标读取失败按 [`AgentTeamError::Meta`]
    /// 报出。
    fn pending<'a>(
        &'a self,
        team_name: &'a str,
        recipient_session: &'a SessionId,
        recipient: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<MailboxEntry>, AgentTeamError>>;

    /// 把收件人会话在 `sender` 分片上的已读位置推进到 `seq`。
    ///
    /// 已读位置只前进不后退：契约把 `SenderCursor::last_read_seq` 定义为"小于等于它的消息都算
    /// 已读、不重新出现"，因此传入比当前更小的 `seq` 不会让已经读过的消息重新出现（按
    /// `max(当前, seq)` 落库，裁决 54）。
    ///
    /// # 错误
    ///
    /// 游标读写失败返回 [`AgentTeamError::Meta`]；会话已不再活跃（`NotActive`）同样落在
    /// 这个变体上，表示这次已读位置没有落盘。
    fn mark_read<'a>(
        &'a self,
        team_name: &'a str,
        recipient_session: &'a SessionId,
        recipient: &'a str,
        sender: &'a str,
        seq: u64,
    ) -> BoxFuture<'a, Result<(), AgentTeamError>>;
}

/// 追加一条消息所需的字段：`seq`、`message_id` 与 `timestamp` 由消息箱层生成。
///
/// `sender` 与 `recipient` 必须与 [`Mailbox::append`] 的同名参数一致（路径由参数决定，字段只
/// 用于调试断言）；其余字段原样进 [`MailboxEntry`]。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NewMailboxEntry {
    /// 发送者名；必须与 [`Mailbox::append`] 的 `sender` 参数一致。
    pub sender: String,
    /// 收件人名；必须与 [`Mailbox::append`] 的 `recipient` 参数一致。
    pub recipient: String,
    /// 纯文本正文；协议消息可以为 `None`。
    pub body: Option<String>,
    /// 结构化协议消息；普通文本消息为 `None`。
    pub structured: Option<StructuredMessage>,
    /// 协议请求标识：关闭、模式切换与任务分派按它匹配答复。
    pub request_id: Option<String>,
    /// 请求有效期；`None` 表示不过期。
    pub expires_at: Option<DateTime<Utc>>,
}

/// 基于存储、文件系统与会话元数据契约的消息箱层。
///
/// 上游三个服务各自只做一件事（见模块文档）：本层只负责编排"读目录 → 读分片 → 合并 → 过滤"
/// 与"追加 → 推进游标"，不缓存任何消息，也不自己发事件。
pub struct MailboxLayer {
    /// 存储服务：分片的追加与按记录偏移读取。
    storage: Arc<StorageService>,
    /// 文件系统服务：收件人目录的枚举与分片路径到存储路径的映射。
    fs: Arc<FileSystemService>,
    /// 会话元数据服务：按收件人会话存已读游标。
    meta: Arc<SessionMetaService>,
    /// 团队目录布局；分片路径由它算。
    paths: TeamPaths,
    /// 域内取消信号：装配在代次退出时先 `cancel` 再 drain。
    signal: CancellationToken,
}

impl MailboxLayer {
    /// 用上游服务、目录布局与域内取消信号构造消息箱层。
    pub fn new(
        storage: Arc<StorageService>,
        fs: Arc<FileSystemService>,
        meta: Arc<SessionMetaService>,
        paths: TeamPaths,
        signal: CancellationToken,
    ) -> Self {
        Self {
            storage,
            fs,
            meta,
            paths,
            signal,
        }
    }

    /// 读出一份分片的全部记录（上限见模块文档）。
    ///
    /// 返回 `None` 表示**整份分片**读不出来（读写失败、或某一行不是合法 JSON）：调用方据此降级。
    /// 形状不合 [`MailboxEntry`] 的记录只跳过那一条并记一次 WARN——与 [`MailboxLayer::next_seq`]
    /// 同一口径（裁决 57），两处不会对同一条坏记录给出不同结论。
    async fn read_shard(&self, sender: &str, target: &FsTarget) -> Option<Vec<MailboxEntry>> {
        let path = self.fs.process_path(target);
        let records = self.storage.read_jsonl(path, 0, SHARD_RECORDS).await.ok()?;
        let mut entries = Vec::with_capacity(records.len());
        let mut malformed = 0usize;
        for record in records {
            match serde_json::from_value::<MailboxEntry>(record) {
                Ok(entry) => entries.push(entry),
                Err(_) => malformed += 1,
            }
        }
        if malformed > 0 {
            agent_telemetry::event!(
                Warn,
                "a mailbox shard holds records that are not mailbox entries",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                sender,
                malformed,
                "a mailbox shard holds records that are not mailbox entries"
            );
        }
        Some(entries)
    }

    /// 算出下一个 `seq`：分片里已有最大序号 + 1；分片不存在时从 1 开始。
    ///
    /// 读不出来的分片无法给出序号，按 [`AgentTeamError::MailboxWriteFailed`] 报错：
    /// 猜一个序号会让游标与消息错位，比重发一条更糟。
    ///
    /// 形状不合 [`MailboxEntry`] 的记录跳过并记一次 WARN：它们不贡献序号（`seq` 本来就该等于
    /// 记录位置，见模块文档的已知边界），这里也不因此拒绝写入——拒绝会让一支已经出问题的邮箱
    /// 永远收不到新消息。
    async fn next_seq(&self, sender: &str, path: &Path) -> Result<u64, AgentTeamError> {
        let records = match self
            .storage
            .read_jsonl(path.to_path_buf(), 0, SHARD_RECORDS)
            .await
        {
            Ok(records) => records,
            Err(StorageError::FileNotFound) => return Ok(1),
            Err(error) => {
                return Err(AgentTeamError::MailboxWriteFailed {
                    detail: storage_detail("the mailbox shard could not be read", &error),
                });
            }
        };
        let mut highest = 0u64;
        let mut malformed = 0usize;
        for record in records {
            match serde_json::from_value::<MailboxEntry>(record) {
                Ok(entry) => highest = highest.max(entry.seq),
                Err(_) => malformed += 1,
            }
        }
        if malformed > 0 {
            agent_telemetry::event!(
                Warn,
                "a mailbox shard holds records that are not mailbox entries; the sequence skips them",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                sender,
                malformed,
                "a mailbox shard holds records that are not mailbox entries; the sequence skips them"
            );
        }
        Ok(highest.saturating_add(1))
    }

    /// 读收件人会话的游标；没有游标时返回空游标（版本 0）。
    ///
    /// 上游失败只回固定句子（`detail` 不带上游原文），日志只记错误类别（[`meta_kind`]）：
    /// `MetaError` 的文案里有上游插件名、字段名与自由文本，可能含本机路径（裁决 58）。
    async fn read_cursor(&self, session_id: &SessionId) -> Result<MailboxCursor, AgentTeamError> {
        match self
            .meta
            .api
            .get_session_meta(session_id, CURSOR_PLUGIN, CURSOR_NAME)
            .await
        {
            Ok(None) => Ok(empty_cursor()),
            Ok(Some(value)) => {
                serde_json::from_value::<MailboxCursor>(value).map_err(|_| AgentTeamError::Meta {
                    detail: "the mailbox cursor could not be decoded".to_owned(),
                })
            }
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "the mailbox cursor could not be read",
                    session_id = &session_id,
                );
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    session_id = %session_id,
                    kind = meta_kind(&error),
                    "the mailbox cursor could not be read"
                );
                Err(AgentTeamError::Meta {
                    detail: CURSOR_UNREADABLE.to_owned(),
                })
            }
        }
    }
}

impl Mailbox for MailboxLayer {
    /// 见 [`Mailbox::append`]：先建目录，再取序号，最后追加。
    fn append<'a>(
        &'a self,
        team_name: &'a str,
        recipient: &'a str,
        sender: &'a str,
        entry: NewMailboxEntry,
    ) -> BoxFuture<'a, Result<u64, AgentTeamError>> {
        Box::pin(async move {
            debug_assert_eq!(
                (entry.sender.as_str(), entry.recipient.as_str()),
                (sender, recipient),
                "the mailbox entry must name the same sender and recipient as its shard"
            );
            self.paths
                .ensure_mailbox_dir(team_name, recipient)
                .map_err(|_| AgentTeamError::MailboxWriteFailed {
                    detail: "the mailbox directory could not be created".to_owned(),
                })?;
            let path = self.paths.shard_path(team_name, recipient, sender);
            let seq = self.next_seq(sender, &path).await?;
            let message = MailboxEntry {
                seq,
                message_id: next_message_id(seq),
                sender: sender.to_owned(),
                recipient: recipient.to_owned(),
                body: entry.body,
                structured: entry.structured,
                request_id: entry.request_id,
                expires_at: entry.expires_at,
                timestamp: Utc::now(),
            };
            let value =
                serde_json::to_value(&message).map_err(|_| AgentTeamError::MailboxWriteFailed {
                    detail: "the mailbox entry could not be serialised".to_owned(),
                })?;
            self.storage
                .append_jsonl(path, value)
                .await
                .map_err(|error| AgentTeamError::MailboxWriteFailed {
                    detail: storage_detail("the mailbox shard could not be written", &error),
                })?;
            Ok(seq)
        })
    }

    /// 见 [`Mailbox::pending`]：逐分片读取、按游标过滤、归并后截断到 `limit`。
    fn pending<'a>(
        &'a self,
        team_name: &'a str,
        recipient_session: &'a SessionId,
        recipient: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<MailboxEntry>, AgentTeamError>> {
        Box::pin(async move {
            let dir = self.paths.mailbox_dir(team_name, recipient);
            let target = self
                .fs
                .resolve(&dir, None, &self.signal)
                .await
                .map_err(|error| mailbox_read_error(&error))?;
            let entries = match self.fs.list_dir(&target, &self.signal).await {
                Ok(entries) => entries,
                // 还没有邮箱目录：一条消息都没有，不是错误。
                Err(error) if missing(&error) => return Ok(Vec::new()),
                // 其余情况一律报读取失败：目录不可读、路径存在但不是目录（配置错误）都不能读成
                // "没有消息"（裁决 56）。
                Err(error) => return Err(mailbox_read_error(&error)),
            };
            let cursor = self.read_cursor(recipient_session).await?;
            let mut shards = 0usize;
            let mut unreadable = 0usize;
            let mut fresh = Vec::new();
            for shard in entries {
                if shard.kind != FsEntryType::File {
                    continue;
                }
                let Some(sender) = sender_of(&shard.name) else {
                    continue;
                };
                // 分片名是磁盘上的既有数据：不是单段名字就跳过，避免把怪名字当成发送者名回传给
                // 调用方（下一次 `append` 会在 `shard_path` 的断言上炸）。
                if !is_single_segment(sender) {
                    agent_telemetry::event!(
                        Warn,
                        "a mailbox shard whose sender name is not one path segment was skipped",
                    );
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        team_name,
                        recipient,
                        "a mailbox shard whose sender name is not one path segment was skipped"
                    );
                    continue;
                }
                shards += 1;
                match self.read_shard(sender, &shard.target).await {
                    Some(records) => {
                        fresh.extend(records.into_iter().filter(|entry| unread(&cursor, entry)));
                    }
                    None => {
                        unreadable += 1;
                        agent_telemetry::event!(
                            Warn,
                            "a mailbox shard could not be read and was skipped",
                        );
                        tracing::warn!(
                            target: crate::LOG_TARGET,
                            team_name,
                            recipient,
                            sender,
                            "a mailbox shard could not be read and was skipped"
                        );
                    }
                }
            }
            // 一条分片都没读出来时不能返回空列表：那等于把"读不到"谎报成"没有消息"。
            if shards > 0 && unreadable == shards {
                return Err(AgentTeamError::MailboxRead {
                    detail: "every mailbox shard of the recipient is unreadable".to_owned(),
                });
            }
            Ok(merge_pending(fresh, limit))
        })
    }

    /// 见 [`Mailbox::mark_read`]：读游标、只推进这一个发送者、写回。
    fn mark_read<'a>(
        &'a self,
        _team_name: &'a str,
        recipient_session: &'a SessionId,
        _recipient: &'a str,
        sender: &'a str,
        seq: u64,
    ) -> BoxFuture<'a, Result<(), AgentTeamError>> {
        Box::pin(async move {
            let mut cursor = self.read_cursor(recipient_session).await?;
            let previous = cursor
                .cursors
                .get(sender)
                .map_or(0, |entry| entry.last_read_seq);
            cursor.cursors.insert(
                sender.to_owned(),
                SenderCursor {
                    // 只前进不后退：契约把 `last_read_seq` 定义为"小于等于它的消息都算已读"，
                    // 倒退会让已经读过的消息重新出现（裁决 54）。
                    last_read_seq: previous.max(seq),
                    read_at: Utc::now(),
                },
            );
            cursor.revision = cursor.revision.saturating_add(1);
            let value = serde_json::to_value(&cursor).map_err(|_| AgentTeamError::Meta {
                detail: "the mailbox cursor could not be serialised".to_owned(),
            })?;
            match self
                .meta
                .api
                .set_session_meta(SetSessionMetaParams {
                    session_id: recipient_session.clone(),
                    plugin_name: CURSOR_PLUGIN.to_owned(),
                    name: CURSOR_NAME.to_owned(),
                    value,
                    operation_id: None,
                    expected_revision: None,
                    expected_metadata_projection_revision: None,
                })
                .await
            {
                Ok(_) => Ok(()),
                Err(error) => {
                    // 只记错误类别：上游原文可能带路径，既不进 `detail` 也不进日志（裁决 58）。
                    agent_telemetry::event!(
                        Warn,
                        "the mailbox cursor could not be written",
                        session_id = &recipient_session,
                    );
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        session_id = %recipient_session,
                        kind = meta_kind(&error),
                        "the mailbox cursor could not be written"
                    );
                    Err(AgentTeamError::Meta {
                        detail: CURSOR_UNWRITABLE.to_owned(),
                    })
                }
            }
        })
    }
}

/// 空游标：版本 0、没有任何发送者位置。
fn empty_cursor() -> MailboxCursor {
    MailboxCursor {
        revision: 0,
        cursors: BTreeMap::new(),
    }
}

/// 生成消息标识：`msg-<seq>-<uuid>`，跨分片唯一，便于事件关联与去重。
fn next_message_id(seq: u64) -> String {
    format!("msg-{seq}-{}", Uuid::new_v4())
}

/// 一条消息对当前游标是否未读：序号大于该发送者的已读位置才算未读。
fn unread(cursor: &MailboxCursor, entry: &MailboxEntry) -> bool {
    let last_read = cursor
        .cursors
        .get(&entry.sender)
        .map_or(0, |sender| sender.last_read_seq);
    entry.seq > last_read
}

/// 按 `(timestamp, sender, seq)` 归并并截断到 `limit` 条。
///
/// 三个键依次打破平局：同一毫秒内的多条消息按发送者名排，同一发送者的多条按序号排，因此结果
/// 是确定顺序，调用方的分页不会因为归并顺序而抖动。
fn merge_pending(mut entries: Vec<MailboxEntry>, limit: usize) -> Vec<MailboxEntry> {
    entries.sort_by(|left, right| {
        (left.timestamp, &left.sender, left.seq).cmp(&(right.timestamp, &right.sender, right.seq))
    });
    entries.truncate(limit);
    entries
}

/// 从分片文件名取出发送者名；不是 `.jsonl` 的条目返回 `None`（调用方安静跳过）。
fn sender_of(name: &std::ffi::OsStr) -> Option<&str> {
    name.to_str()?.strip_suffix(&format!(".{SHARD_EXTENSION}"))
}

/// 判断一次列目录失败是不是"邮箱目录还不存在"。
///
/// **只有** `NotFound` 算：`NotDirectory`（路径存在但不是目录）是配置错误，必须报
/// [`AgentTeamError::MailboxRead`] 而不是"没有消息"（裁决 56）。
fn missing(error: &FsError) -> bool {
    error.code == FsErrorCode::NotFound
}

/// 把一个 session-meta 失败压成稳定的**类别**名，只用于日志属性。
///
/// 日志属性不能带路径或上游自由文本（裁决 58），因此这里只给变体名；取值与契约变体一一对应，
/// 新增变体时这个 `match` 会先编译失败，提醒补一个类别名。
fn meta_kind(error: &MetaError) -> &'static str {
    match error {
        MetaError::Rejected { .. } => "rejected",
        MetaError::Persist { .. } => "persist",
        MetaError::Stale { .. } => "stale",
        MetaError::NotActive { .. } => "not_active",
    }
}

/// 把上游 fs 失败压成一句**路径无关**的诊断（理由见档案层同名函数）。
fn mailbox_read_error(error: &FsError) -> AgentTeamError {
    AgentTeamError::MailboxRead {
        detail: format!(
            "the mailbox directory could not be listed: {}",
            error.code.as_str()
        ),
    }
}

/// 把上游存储失败压成一句**路径无关**的诊断。
///
/// 存储契约的 `Display` 会带上路径（`InvalidPath`/`Io`），因此这里按变体给出固定说明，只保留
/// "哪一步失败 + 为什么"这一类可诊断信息。
fn storage_detail(stage: &str, error: &StorageError) -> String {
    let reason = match error {
        StorageError::FileNotFound => "the mailbox shard does not exist",
        StorageError::RecoveryRequired { .. } => "a mailbox shard ends with an incomplete record",
        StorageError::Json { .. } => "a mailbox shard record is not valid JSON",
        StorageError::ResourceLimit(_) => "the mailbox shard exceeds the configured bound",
        StorageError::Closed | StorageError::ResourceFaulted => {
            "the storage service is not accepting operations"
        }
        _ => "the storage operation failed",
    };
    format!("{stage}: {reason}")
}

#[cfg(test)]
#[path = "../../tests/unit/team/mailbox/tests.rs"]
mod tests;
