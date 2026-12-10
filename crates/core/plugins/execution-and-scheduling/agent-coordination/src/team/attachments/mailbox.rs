//! 团队邮箱的附件：把某个会话的未读消息注入本轮上下文。
//!
//! # 时机与数据源
//!
//! 只在 `AttachmentCollectPhase::TurnStart` 动作：本轮用户输入已提交、上下文尚未组装，正是把
//! "上一轮之后到达的消息"塞进本次请求的位置。数据源只有两个端口：
//!
//! 1. 团队端口（经 [`IdentitySource`] 收窄）：按 `payload.session_id` 反查团队名与成员名——没有
//!    团队身份（普通会话、继承型 fork）就什么都不做。leader 与成员都由同一次反查回答（成员读
//!    归属指针，leader 按档案的 `leader_session` 反查）；
//! 2. [`Mailbox::pending`]：按团队、收件人会话与成员名读未读消息，最多
//!    [`PENDING_LIMIT`] 条。
//!
//! 返回空列表时不追加附件：空段不会往请求里塞一条空消息。
//!
//! # 注入即已读：at-most-once
//!
//! 附件追加进累加器之后，按**每个发送者**把它注入的最大 `seq` 交给 [`Mailbox::mark_read`]：
//! 这批消息不会在下一轮再次出现。游标推进发生在"附件已进入本轮收集结果"之后，而不是"消息已
//! 被模型处理"之后——因此如果本轮在收集结果落盘/提交给模型之前被取消或崩溃，这几条消息就**丢
//! 了**（下次 `pending` 不再返回它们）。这是有意的取舍：另一种做法（不推进或推进失败回滚）会让
//! 同一批消息在每个 `TurnStart` 反复成为新的用户消息，转录线性膨胀且模型反复读同一段内容；相
//! 比之下"极端中断时丢几条汇报"是可接受的代价。成员可以重新汇报，重复注入却会永久污染上下文。
//!
//! # 失败一律降级
//!
//! 身份反查或邮箱读取失败时 [`collect`] 把错误交给调用方，Mapper 记一条只带稳定错误码的 WARN 后
//! 继续本轮收集：附件是尽力而为的输入，一条读不出来的邮箱不该让整轮请求失败。团队身份缺失
//! （`Ok(None)`）不是错误，也不记日志。`mark_read` 失败同样只降级：附件已经进入本轮结果，游标
//! 没推进只意味着下一轮会再注入一次（这次失败是"重复"而不是"丢失"）。
//!
//! # 序列化
//!
//! [`TeammateMailboxAttachment`] 写进转录时渲染成一条文本消息（表头 + 团队 + 收件人 + 每条消息
//! 一行），不写附件块：兜底序列化会包成附件块，而模型接入层会拒绝整次请求。

use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::team::MailboxEntry;
use context_management_contracts::context::context_attachments::{
    Attachment, AttachmentCollectPayload, AttachmentCollectPhase, AttachmentSerializeService,
    AttachmentType,
};
use context_management_contracts::context::service::context_attachments::AttachmentCollectEvent;
use context_management_contracts::session::{Message, SessionError};
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext};

use crate::team::mailbox::Mailbox;

use super::IdentitySource;

/// 一次注入最多带上的未读消息条数。
///
/// 团队邮箱是会话期的短队列，`pending` 自身会按时间归并并截断；这里再给一个与 `pending` 契约
/// 一致的界，避免一整批历史消息在一次请求里撑爆上下文。
pub(crate) const PENDING_LIMIT: usize = 20;

/// 邮箱表头：说明这段内容是发给当前会话的未读消息。
///
/// 这是**模型可见**的文本，与工具载荷、拒绝文案同语言（英文）；模块内的中文叙述只写给维护者。
const HEADER: &str = "Teammate mailbox (messages waiting for this session):\n";
/// 团队名那一行的固定前缀。
const TEAM_LABEL: &str = "team: ";
/// 收件人那一行的固定前缀。
const RECIPIENT_LABEL: &str = "recipient: ";
/// 负载类型不符时的固定说明：说明哪里不符预期，不转发上游内容。
const WRONG_PAYLOAD: &str = "the attachment payload is not a teammate mailbox";

/// 团队邮箱附件的载荷（写进转录时序列化为纯文本）。
///
/// 载荷带"渲染所需的一切"：团队名、收件人名，以及按 `pending` 归并顺序排好的消息。消息正文来自
/// 团队邮箱，会直接进入模型上下文；载荷本身不额外携带路径或会话标识。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TeammateMailboxAttachment {
    /// 团队名，序列化后写在表头下方。
    pub team_name: String,
    /// 收件人名（成员名），与 `Mailbox::pending` 的 `recipient` 参数一致。
    pub recipient: String,
    /// 未读消息，按邮箱层给出的 `(timestamp, sender, seq)` 顺序。
    pub entries: Vec<MailboxEntry>,
}

/// 造一份 `AttachmentType::TeammateMailbox` 的序列化服务，交给父模块登记。
pub(crate) fn serializer() -> Box<dyn AttachmentSerializeService> {
    Box::new(TeammateMailboxSerializer)
}

/// 按 `TurnStart` 的收集载荷追加一个邮箱附件，然后把游标推进到已注入的最大序号。
///
/// # 错误
///
/// 原样返回 [`IdentitySource::resolve_identity`]、[`Mailbox::pending`] 或 [`Mailbox::mark_read`]
/// 的错误；Mapper 负责降级（记 WARN 后继续）。会话没有团队身份、邮箱为空时返回 `Ok(())` 且不追加。
pub(crate) async fn collect(
    identity: &dyn IdentitySource,
    mailbox: &dyn Mailbox,
    payload: &mut AttachmentCollectPayload,
) -> Result<(), AgentCoordinationError> {
    if !matches!(payload.phase, AttachmentCollectPhase::TurnStart { .. }) {
        return Ok(());
    }
    let session_id = payload.session_id.clone();
    let Some(identity) = identity.resolve_identity(&session_id).await? else {
        return Ok(());
    };
    let entries = mailbox
        .pending(
            &identity.team_name,
            &session_id,
            &identity.member_name,
            PENDING_LIMIT,
        )
        .await?;
    if entries.is_empty() {
        return Ok(());
    }
    // 每个发送者只把游标推进到本批注入的最大序号：分片按 (sender, recipient) 独立编号，
    // 全局最大值会跳过别的发送者尚未注入的消息。
    let mut injected: BTreeMap<String, u64> = BTreeMap::new();
    for entry in &entries {
        let highest = injected.entry(entry.sender.clone()).or_insert(entry.seq);
        *highest = (*highest).max(entry.seq);
    }
    let team_name = identity.team_name;
    let recipient = identity.member_name;
    payload.attachments.push(Attachment {
        r#type: AttachmentType::TeammateMailbox,
        content: Arc::new(TeammateMailboxAttachment {
            team_name: team_name.clone(),
            recipient: recipient.clone(),
            entries,
        }),
    });
    // 追加之后才推进：见模块文档的"注入即已读"——本轮在落盘前被中断时这批消息会丢，
    // 换来的是不会每个 TurnStart 重复注入同一批消息。
    for (sender, seq) in injected {
        mailbox
            .mark_read(&team_name, &session_id, &recipient, &sender, seq)
            .await?;
    }
    Ok(())
}

/// 把邮箱 Mapper 挂到本次代次的 `context/attachments` waterfall 上。
///
/// 监听器是全局的：它可以看见所有会话的收集事件，处理器按会话身份决定注不注。
///
/// # 错误
///
/// 监听器登记失败返回 [`io::Error`]，由装配决定降级方式。
pub(crate) fn register(
    context: &PluginRunContext,
    identity: Arc<dyn IdentitySource>,
    mailbox: Arc<dyn Mailbox>,
) -> Result<(), io::Error> {
    context
        .on(
            Listener::<AttachmentCollectEvent>::mapper(move |_, mut payload| {
                let identity = Arc::clone(&identity);
                let mailbox = Arc::clone(&mailbox);
                async move {
                    if let Err(error) =
                        collect(identity.as_ref(), mailbox.as_ref(), &mut payload).await
                    {
                        tracing::warn!(
                            session_id = %payload.session_id,
                            code = error.code(),
                            "the teammate mailbox attachment could not be collected"
                        );
                    }
                    Ok(payload)
                }
            })
            .options(ListenerOptions::global()),
        )
        .map(|_| ())
        .map_err(|_| io::Error::other("the teammate mailbox mapper could not be registered"))
}

/// `AttachmentType::TeammateMailbox` 的序列化服务：一条正文本消息。
struct TeammateMailboxSerializer;

impl AttachmentSerializeService for TeammateMailboxSerializer {
    /// 把载荷渲染成一条附件类别的用户消息。
    fn serialize_attachment(&self, attachment: &Attachment) -> Result<Message, SessionError> {
        if attachment.r#type != AttachmentType::TeammateMailbox {
            return Err(SessionError::InvalidInput(WRONG_PAYLOAD.to_owned()));
        }
        let payload = attachment
            .content
            .downcast_ref::<TeammateMailboxAttachment>()
            .ok_or_else(|| SessionError::InvalidInput(WRONG_PAYLOAD.to_owned()))?;
        Ok(render_message(payload))
    }
}

/// 把载荷渲染成一条附件类别的用户消息；正文是固定表头 + 团队 + 收件人 + 每条消息一行。
fn render_message(payload: &TeammateMailboxAttachment) -> Message {
    let mut text = String::from(HEADER);
    text.push_str(TEAM_LABEL);
    text.push_str(&payload.team_name);
    text.push('\n');
    text.push_str(RECIPIENT_LABEL);
    text.push_str(&payload.recipient);
    text.push('\n');
    for entry in &payload.entries {
        text.push_str(&entry_line(entry));
        text.push('\n');
    }
    super::text_message(text)
}

/// 一条消息的文本行：发送者、序号与正文。
///
/// 普通消息用 `body`；协议消息没有正文时把结构化载荷序列化成 JSON（模型能直接读），两者都没有
/// 时写 `(no body)`。正文可能自带换行，这里不做二次缩进——原样保留比改写内容更安全。
fn entry_line(entry: &MailboxEntry) -> String {
    let body = entry
        .body
        .clone()
        .or_else(|| {
            entry
                .structured
                .as_ref()
                .and_then(|structured| serde_json::to_string(structured).ok())
        })
        .unwrap_or_else(|| "(no body)".to_owned());
    format!(
        "- from {} (seq {}, {}): {}",
        entry.sender, entry.seq, entry.timestamp, body
    )
}

#[cfg(test)]
#[path = "../../../tests/unit/team/attachments/mailbox/tests.rs"]
mod tests;
