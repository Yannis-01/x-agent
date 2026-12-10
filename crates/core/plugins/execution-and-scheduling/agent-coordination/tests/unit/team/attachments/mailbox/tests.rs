//! 团队邮箱 Mapper：有未读消息才追加一个 `teammate_mailbox` 附件，空邮箱与无身份都不追加。
//!
//! 用例只需要两个替身：身份层（按会话给固定身份）与邮箱层（按固定列表回答 `pending`）。
//! 入口见 `src/team/attachments/mailbox.rs` 里的 `#[cfg(test)] #[path]`。

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::subagent::BoxFuture;
use agent_coordination_contracts::team::{Identity, MailboxEntry, TeamRole};
use context_management_contracts::context::context_attachments::attachment_subtype;
use context_management_contracts::context::context_attachments::{
    AttachmentCollectPayload, AttachmentCollectPhase,
};
use context_management_contracts::pending_deps::QuerySource;
use context_management_contracts::session::PartKind;
use context_management_contracts::session::{AttachmentMessage, AttachmentMessageExt};
use core_contracts::structured_model::{AdapterMessage, MessageContent, Role};
use core_contracts::{AgentId, CancellationToken, ModelRef, SessionId, TurnId};
use serde_json::json;

use super::*;
use crate::team::mailbox::NewMailboxEntry;

/// 用例里的团队名。
const TEAM: &str = "refactor";
/// 收件人（成员名）。
const MEMBER: &str = "explorer";
/// 有团队身份的会话标识。
const SESSION: &str = "member-session";
/// 不属于任何团队的会话标识。
const OTHER: &str = "other-session";

/// 身份替身：按会话返回固定身份，未登记的会话返回 `None`。
struct FakeIdentity {
    /// 会话 → 身份。
    identities: HashMap<SessionId, Identity>,
}

impl FakeIdentity {
    /// 用一份会话 → 身份表构造替身。
    fn new(identities: Vec<(SessionId, Identity)>) -> Self {
        Self {
            identities: identities.into_iter().collect(),
        }
    }
}

impl IdentitySource for FakeIdentity {
    /// 见 [`IdentitySource::resolve_identity`]：只查表，不碰档案与元数据。
    fn resolve_identity<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<Identity>, AgentCoordinationError>> {
        Box::pin(async move { Ok(self.identities.get(session_id).cloned()) })
    }
}

/// 一次 `pending` 调用的参数快照。
#[derive(Clone, Debug, Eq, PartialEq)]
struct PendingCall {
    /// 团队名。
    team_name: String,
    /// 收件人会话。
    recipient_session: SessionId,
    /// 收件人名。
    recipient: String,
    /// 读取上限。
    limit: usize,
}

/// 一次 `mark_read` 调用的参数快照。
#[derive(Clone, Debug, Eq, PartialEq)]
struct MarkReadCall {
    /// 团队名。
    team_name: String,
    /// 收件人会话。
    recipient_session: SessionId,
    /// 收件人名。
    recipient: String,
    /// 被推进的发送者分片。
    sender: String,
    /// 推进到的序号。
    seq: u64,
}

/// 邮箱替身：按固定列表回答 `pending`，记录 `mark_read` 参数。
struct FakeMailbox {
    /// `pending` 的返回值。
    entries: Vec<MailboxEntry>,
    /// `pending` 的错误（`Some` 时优先于列表）。
    error: Option<AgentCoordinationError>,
    /// `mark_read` 的错误（`Some` 时每次推进都失败）。
    mark_read_error: Option<AgentCoordinationError>,
    /// `pending` 调用记录。
    calls: Mutex<Vec<PendingCall>>,
    /// `mark_read` 调用记录。
    marks: Mutex<Vec<MarkReadCall>>,
}

impl FakeMailbox {
    /// 用一份未读列表构造替身。
    fn with_entries(entries: Vec<MailboxEntry>) -> Self {
        Self {
            entries,
            error: None,
            mark_read_error: None,
            calls: Mutex::new(Vec::new()),
            marks: Mutex::new(Vec::new()),
        }
    }

    /// 用一次读取失败构造替身。
    fn failing(error: AgentCoordinationError) -> Self {
        Self {
            entries: Vec::new(),
            error: Some(error),
            mark_read_error: None,
            calls: Mutex::new(Vec::new()),
            marks: Mutex::new(Vec::new()),
        }
    }

    /// 用一份未读列表与一次游标写失败构造替身。
    fn without_cursor(entries: Vec<MailboxEntry>, error: AgentCoordinationError) -> Self {
        Self {
            entries,
            error: None,
            mark_read_error: Some(error),
            calls: Mutex::new(Vec::new()),
            marks: Mutex::new(Vec::new()),
        }
    }

    /// 取 `pending` 的调用记录；`Mutex` 中毒时沿用内部数据。
    fn calls(&self) -> MutexGuard<'_, Vec<PendingCall>> {
        self.calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 取 `mark_read` 的调用记录；`Mutex` 中毒时沿用内部数据。
    fn marks(&self) -> MutexGuard<'_, Vec<MarkReadCall>> {
        self.marks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Mailbox for FakeMailbox {
    /// 邮箱 Mapper 从不写消息。
    fn append<'a>(
        &'a self,
        _team_name: &'a str,
        _recipient: &'a str,
        _sender: &'a str,
        _entry: NewMailboxEntry,
    ) -> BoxFuture<'a, Result<u64, AgentCoordinationError>> {
        Box::pin(async { unimplemented!("the mailbox mapper never appends a message") })
    }

    /// 见 [`Mailbox::pending`]：记录参数后返回固定列表或固定错误。
    fn pending<'a>(
        &'a self,
        team_name: &'a str,
        recipient_session: &'a SessionId,
        recipient: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<MailboxEntry>, AgentCoordinationError>> {
        self.calls().push(PendingCall {
            team_name: team_name.to_owned(),
            recipient_session: recipient_session.clone(),
            recipient: recipient.to_owned(),
            limit,
        });
        Box::pin(async move {
            match &self.error {
                Some(error) => Err(error.clone()),
                None => Ok(self.entries.clone()),
            }
        })
    }

    /// 见 [`Mailbox::mark_read`]：记录参数后按脚本成功或失败。
    fn mark_read<'a>(
        &'a self,
        team_name: &'a str,
        recipient_session: &'a SessionId,
        recipient: &'a str,
        sender: &'a str,
        seq: u64,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>> {
        self.marks().push(MarkReadCall {
            team_name: team_name.to_owned(),
            recipient_session: recipient_session.clone(),
            recipient: recipient.to_owned(),
            sender: sender.to_owned(),
            seq,
        });
        Box::pin(async move {
            match &self.mark_read_error {
                Some(error) => Err(error.clone()),
                None => Ok(()),
            }
        })
    }
}

/// 成员身份的固定内容。
fn identity() -> Identity {
    Identity {
        team_id: "team-1".to_owned(),
        team_name: TEAM.to_owned(),
        member_id: "member-1".to_owned(),
        member_name: MEMBER.to_owned(),
        color: Some("#8b5cf6".to_owned()),
        role: TeamRole::Member,
        member_agent_id: AgentId::from("agent-1"),
    }
}

/// 一条未读消息。
fn entry(seq: u64, sender: &str, body: &str) -> MailboxEntry {
    MailboxEntry {
        seq,
        message_id: format!("msg-{seq}"),
        sender: sender.to_owned(),
        recipient: MEMBER.to_owned(),
        body: Some(body.to_owned()),
        structured: None,
        request_id: None,
        expires_at: None,
        timestamp: chrono::Utc::now(),
    }
}

/// 一次收集的载荷；附件累加器为空。
fn payload(session: &str, phase: AttachmentCollectPhase) -> AttachmentCollectPayload {
    AttachmentCollectPayload {
        session_id: SessionId::from(session),
        query_source: QuerySource("main".to_owned()),
        model: ModelRef {
            provider_id: Some("main".to_owned()),
            model_id: "model-x".to_owned(),
        },
        messages: Vec::new(),
        cancellation: CancellationToken::new(),
        phase,
        attachments: Vec::new(),
    }
}

/// `TurnStart` 时机。
fn turn_start() -> AttachmentCollectPhase {
    AttachmentCollectPhase::TurnStart {
        turn_id: TurnId::from("turn-1"),
    }
}

/// 从模型消息里取出纯文本；出现非文本内容即断言失败。
fn text_of(message: &AdapterMessage) -> &str {
    match &message.content {
        MessageContent::Text(text) => text,
        other => panic!("a team attachment must be plain text, got {other:?}"),
    }
}

#[tokio::test]
async fn pending_entries_become_exactly_one_attachment_and_advance_the_cursor() {
    let identity = FakeIdentity::new(vec![(SessionId::from(SESSION), identity())]);
    // 两个发送者、三个分片序号：reviewer 的最大序号是 2，tester 是 1。游标必须按发送者推进，
    // 一个全局最大值会跳过 tester 自己的位置。
    let entries = vec![
        entry(1, "reviewer", "the first review is done"),
        entry(1, "tester", "the suite is green"),
        entry(2, "reviewer", "the second review is done"),
    ];
    let mailbox = FakeMailbox::with_entries(entries.clone());
    let mut payload = payload(SESSION, turn_start());
    // 别的监听器已经追加过附件：本层必须追加而不是替换。
    payload.attachments.push(AttachmentMessage::new(
        attachment_subtype::STEER,
        json!("an earlier listener"),
    ));

    collect(&identity, &mailbox, &mut payload)
        .await
        .expect("the identity and the mailbox answer");

    assert_eq!(
        payload.attachments.len(),
        2,
        "the mailbox attachment is appended after the existing one"
    );
    assert_eq!(
        payload.attachments[0].subtype,
        attachment_subtype::STEER,
        "another listener's attachment survives"
    );
    assert_eq!(
        payload.attachments[1].subtype,
        attachment_subtype::TEAMMATE_MAILBOX
    );
    // 附件只保存渲染好的文本：界面上显示为文本片段，模型消息由序列化服务从它得到。
    assert_eq!(
        payload.attachments[1].content,
        json!(render_text(&TeammateMailboxAttachment {
            team_name: TEAM.to_owned(),
            recipient: MEMBER.to_owned(),
            entries,
        })),
        "the attachment carries the rendered mailbox and nothing else"
    );
    assert_eq!(payload.attachments[1].part_kind, Some(PartKind::Text));
    assert_eq!(
        mailbox.calls().as_slice(),
        &[PendingCall {
            team_name: TEAM.to_owned(),
            recipient_session: SessionId::from(SESSION),
            recipient: MEMBER.to_owned(),
            limit: PENDING_LIMIT,
        }],
        "the mail is read for this session, this member and the bounded limit"
    );
    assert_eq!(
        mailbox.marks().as_slice(),
        &[
            MarkReadCall {
                team_name: TEAM.to_owned(),
                recipient_session: SessionId::from(SESSION),
                recipient: MEMBER.to_owned(),
                sender: "reviewer".to_owned(),
                seq: 2,
            },
            MarkReadCall {
                team_name: TEAM.to_owned(),
                recipient_session: SessionId::from(SESSION),
                recipient: MEMBER.to_owned(),
                sender: "tester".to_owned(),
                seq: 1,
            },
        ],
        "each sender's cursor advances to its own maximum injected seq"
    );
}

#[tokio::test]
async fn an_empty_mailbox_yields_nothing_and_advances_nothing() {
    let identity = FakeIdentity::new(vec![(SessionId::from(SESSION), identity())]);
    let mailbox = FakeMailbox::with_entries(Vec::new());
    let mut payload = payload(SESSION, turn_start());

    collect(&identity, &mailbox, &mut payload)
        .await
        .expect("an empty mailbox is not an error");

    assert!(
        payload.attachments.is_empty(),
        "an empty mailbox must not produce an empty attachment message"
    );
    assert!(
        mailbox.marks().is_empty(),
        "no cursor is advanced when nothing is injected"
    );
}

#[tokio::test]
async fn a_session_without_team_identity_yields_nothing() {
    let identity = FakeIdentity::new(Vec::new());
    let mailbox = FakeMailbox::with_entries(vec![entry(1, "reviewer", "unread")]);
    let mut payload = payload(OTHER, turn_start());

    collect(&identity, &mailbox, &mut payload)
        .await
        .expect("no team identity is not an error");

    assert!(
        payload.attachments.is_empty(),
        "a session outside every team gets no mailbox attachment"
    );
    assert!(
        mailbox.calls().is_empty(),
        "the mailbox is not read without an identity"
    );
}

#[tokio::test]
async fn another_phase_is_ignored() {
    let identity = FakeIdentity::new(vec![(SessionId::from(SESSION), identity())]);
    let mailbox = FakeMailbox::with_entries(vec![entry(1, "reviewer", "unread")]);
    let mut payload = payload(
        SESSION,
        AttachmentCollectPhase::ContextAssembly {
            context_window: 200_000,
            max_input: 180_000,
            max_output: 8_000,
        },
    );

    collect(&identity, &mailbox, &mut payload)
        .await
        .expect("the wrong phase is skipped, not an error");

    assert!(
        payload.attachments.is_empty(),
        "the mailbox is only drained at TurnStart"
    );
    assert!(
        mailbox.calls().is_empty(),
        "no mailbox read happens outside TurnStart"
    );
}

#[tokio::test]
async fn a_read_failure_is_reported_to_the_mapper() {
    let identity = FakeIdentity::new(vec![(SessionId::from(SESSION), identity())]);
    let mailbox = FakeMailbox::failing(AgentCoordinationError::MailboxRead {
        detail: "every mailbox shard of the recipient is unreadable".to_owned(),
    });
    let mut payload = payload(SESSION, turn_start());

    let error = collect(&identity, &mailbox, &mut payload)
        .await
        .expect_err("a real read failure is not hidden as 'no messages'");

    assert!(
        matches!(error, AgentCoordinationError::MailboxRead { .. }),
        "the read failure keeps its family: {error:?}"
    );
    assert!(payload.attachments.is_empty());
}

#[tokio::test]
async fn a_cursor_failure_does_not_undo_the_injected_attachment() {
    // 游标推进在附件追加之后：写游标失败时本轮仍然注入（代价是下一轮会再收到一次），
    // 而不是把已经读到的消息丢掉。
    let identity = FakeIdentity::new(vec![(SessionId::from(SESSION), identity())]);
    let mailbox = FakeMailbox::without_cursor(
        vec![entry(1, "reviewer", "unread")],
        AgentCoordinationError::Meta {
            detail: "the mailbox cursor could not be written".to_owned(),
        },
    );
    let mut payload = payload(SESSION, turn_start());

    let error = collect(&identity, &mailbox, &mut payload)
        .await
        .expect_err("the cursor failure is reported to the mapper");

    assert!(
        matches!(error, AgentCoordinationError::Meta { .. }),
        "the cursor failure keeps its family: {error:?}"
    );
    assert_eq!(
        payload.attachments.len(),
        1,
        "the attachment was appended before the cursor write was attempted"
    );
    assert_eq!(
        payload.attachments[0].subtype,
        attachment_subtype::TEAMMATE_MAILBOX
    );
}

#[tokio::test]
async fn the_serializer_sends_every_entry_as_one_user_text_message() {
    let attachment = AttachmentMessage::text(
        attachment_subtype::TEAMMATE_MAILBOX,
        render_text(&TeammateMailboxAttachment {
            team_name: TEAM.to_owned(),
            recipient: MEMBER.to_owned(),
            entries: vec![
                entry(1, "reviewer", "the first review is done"),
                entry(2, "tester", "the suite is green"),
            ],
        }),
    );

    let message = serializer()
        .serialize_attachment(&attachment)
        .expect("the mailbox text is sent to the model");
    assert_eq!(message.role, Role::User);
    let text = text_of(&message);

    assert!(
        text.starts_with(HEADER),
        "the fixed header comes first: {text:?}"
    );
    assert!(text.contains(TEAM), "the team name is present: {text:?}");
    assert!(text.contains(MEMBER), "the recipient is present: {text:?}");
    assert!(
        text.contains("the first review is done") && text.contains("the suite is green"),
        "every message body is present: {text:?}"
    );
    assert!(
        text.contains("reviewer") && text.contains("tester"),
        "every sender is present: {text:?}"
    );
}

#[tokio::test]
async fn content_that_is_not_text_produces_no_model_message() {
    let attachment =
        AttachmentMessage::new(attachment_subtype::TEAMMATE_MAILBOX, json!({"entries": []}));

    let message = serializer().serialize_attachment(&attachment);

    // 序列化服务不猜测：内容不是渲染好的文本时转换失败，附件留在请求之外。
    assert!(
        message.is_err(),
        "the serializer refuses to guess: {message:?}"
    );
}
