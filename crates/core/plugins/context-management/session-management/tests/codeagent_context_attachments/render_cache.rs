//! 附件模型消息的缓存与序列化服务的登记表：只缓存调用序列化服务得到的结果，并按会话的视图清理；
//! 没有登记序列化服务的提供方类型转换失败；只存在于请求里的附件消息不进缓存。

use super::*;
use context_management_contracts::context::context_attachments::AttachmentSerializeService;
use context_management_contracts::session::{AttachmentMessageExt, MessageHeadExt, SessionError};
use model_access_contracts::inference::{AdapterMessage, MessageContent, Role};
use serde_json::Value;

/// 记录调用次数的序列化服务：结构化元数据给模型一条固定的用户侧文本。
struct CountingSerializer {
    calls: Arc<AtomicUsize>,
}

impl AttachmentSerializeService for CountingSerializer {
    fn serialize_attachment(
        &self,
        _attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        self.calls.fetch_add(1_usize, Ordering::SeqCst);
        Ok(AdapterMessage {
            role: Role::User,
            content: MessageContent::Text("rendered from metadata".to_owned()),
        })
    }
}

/// 把附件的字符串正文原样作为一条用户侧文本的序列化服务。
struct TextSerializer;

impl AttachmentSerializeService for TextSerializer {
    fn serialize_attachment(
        &self,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        attachment
            .content
            .as_str()
            .map(|text| AdapterMessage {
                role: Role::User,
                content: MessageContent::Text(text.to_owned()),
            })
            .ok_or_else(|| {
                SessionError::InvalidInput("the attachment has no text content".to_owned())
            })
    }
}

struct SerializerHarness {
    attachments: ContextAttachments,
    /// `file` 的序列化服务被调用的次数。
    calls: Arc<AtomicUsize>,
    _run_fiber: FiberHandle,
    _runtime: Runtime,
    _env: EnvLock,
}

/// 挂载 context-attachments，并为 `file` 登记序列化服务。
async fn serializer_harness() -> SerializerHarness {
    let env = env_lock(false);
    let (runtime, root) = support::runtime();
    let (run, run_fiber) = support::plugin_run_context(&root).await;
    let calls = Arc::new(AtomicUsize::new(0_usize));
    let service = Arc::new(SessionService {
        api: Box::new(support::FakeSession::new()),
    });
    let attachments = ContextAttachments::new(service, run);
    ContextAttachmentsApi::register_attachment_serialize_service(
        &attachments,
        FILE_SUBTYPE,
        Box::new(CountingSerializer {
            calls: Arc::clone(&calls),
        }),
    )
    .expect("a fresh attachment service accepts the registration");
    SerializerHarness {
        attachments,
        calls,
        _run_fiber: run_fiber,
        _runtime: runtime,
        _env: env,
    }
}

/// 一条附件消息：`uuid` 用来定位缓存条目，内容是元数据。
fn attachment_message(uuid: &str, subtype: &str, content: Value) -> AttachmentMessage {
    AttachmentMessage {
        head: MessageHead {
            uuid: uuid.to_owned(),
            ..MessageHead::new()
        },
        subtype: subtype.to_owned(),
        content,
        part_kind: None,
    }
}

/// 没有登记序列化服务的提供方类型转换失败：字符串内容也不发给模型，不进缓存。
#[tokio::test]
async fn string_content_without_a_registered_serializer_is_not_sent() {
    let harness = serializer_harness().await;
    let session_id = SessionId::from("unregistered");
    let attachment = attachment_message("uuid-text", DOCUMENT_SUBTYPE, json!("read me"));

    assert!(matches!(
        harness
            .attachments
            .serialize_attachment(&session_id, &attachment),
        Err(SessionError::InvalidInput(_))
    ));
    assert_eq!(harness.calls.load(Ordering::SeqCst), 0_usize);
    assert_eq!(
        harness.attachments.cached_model_message_count(&session_id),
        0_usize
    );
}

/// 自留项（上下文插件自己产生的文本附件）的序列化服务经登记接口登记：登记前转换失败，登记后
/// 字符串内容作为一条用户侧文本发给模型，结果同样进入缓存；同一提供方类型不能重复登记。
/// 日期提醒额外包一层 `system-reminder`，并提醒模型不要向用户复述这次系统注入。
#[tokio::test]
async fn the_plugins_own_text_attachments_are_sent_as_user_text() {
    let harness = serializer_harness().await;
    let session_id = SessionId::from("self-retained");
    let date_content = "Today's date is 2026-12-10.";
    let attachment = attachment_message(
        "uuid-date",
        attachment_subtype::DATE_CHANGE,
        json!(date_content),
    );

    // 新建的附件服务没有预置任何序列化服务。
    assert!(
        harness
            .attachments
            .serialize_attachment(&session_id, &attachment)
            .is_err()
    );
    harness
        .attachments
        .register_self_retained_serializers()
        .expect("a fresh attachment service accepts the registration");
    let model = harness
        .attachments
        .serialize_attachment(&session_id, &attachment)
        .expect("the self-retained text attachment is registered");

    assert!(matches!(
        model,
        AdapterMessage {
            role: Role::User,
            content: MessageContent::Text(text)
        } if text == format!(
            "<system-reminder>\n{date_content}\n\
             DO NOT mention this to user explicitly because they are already aware.\n\
             </system-reminder>"
        )
    ));
    // 输出用量附件已移除，自留项只剩跨日通知与上下文用量两类文本附件。
    let usage = attachment_message(
        "uuid-token-usage",
        attachment_subtype::TOKEN_USAGE,
        json!("12 tokens"),
    );
    assert!(
        matches!(
            harness
                .attachments
                .serialize_attachment(&session_id, &usage),
            Ok(AdapterMessage {
                role: Role::User,
                content: MessageContent::Text(text)
            }) if text == "12 tokens"
        ),
        "token_usage"
    );
    assert_eq!(harness.calls.load(Ordering::SeqCst), 0_usize);
    assert_eq!(
        harness.attachments.cached_model_message_count(&session_id),
        2_usize
    );

    // 自留项的序列化服务只接受字符串正文：结构化元数据转换失败，也不进缓存。
    let structured = attachment_message(
        "uuid-usage-structured",
        attachment_subtype::TOKEN_USAGE,
        json!({ "tokens": 12_u32 }),
    );
    assert!(
        harness
            .attachments
            .serialize_attachment(&session_id, &structured)
            .is_err()
    );
    assert_eq!(
        harness.attachments.cached_model_message_count(&session_id),
        2_usize
    );

    // 重复登记被拒绝：两个提供方类型都已经有了序列化服务。
    assert!(matches!(
        harness.attachments.register_self_retained_serializers(),
        Err(SessionError::InvalidInput(_))
    ));
}

/// 同一提供方类型只允许登记一次：第二次登记被拒绝，第一次登记的服务继续生效。
#[tokio::test]
async fn registering_the_same_subtype_twice_is_refused() {
    let harness = serializer_harness().await;
    let session_id = SessionId::from("duplicate");
    let attachment = attachment_message("uuid-file", FILE_SUBTYPE, json!({"path": "a.rs"}));

    let second = ContextAttachmentsApi::register_attachment_serialize_service(
        &harness.attachments,
        FILE_SUBTYPE,
        Box::new(CountingSerializer {
            calls: Arc::new(AtomicUsize::new(0_usize)),
        }),
    );

    assert!(
        matches!(second, Err(SessionError::InvalidInput(_))),
        "the first registration is kept: {second:?}"
    );
    let model = harness
        .attachments
        .serialize_attachment(&session_id, &attachment)
        .expect("the first serializer still serves the subtype");
    assert!(matches!(
        model.content,
        MessageContent::Text(text) if text == "rendered from metadata"
    ));
    assert_eq!(harness.calls.load(Ordering::SeqCst), 1_usize);
}

/// 没有登记序列化服务的结构化附件不发给模型，也不进缓存；之后登记的序列化服务对同一条消息生效。
#[tokio::test]
async fn structured_content_without_a_serializer_is_not_sent_and_not_cached() {
    let harness = serializer_harness().await;
    let session_id = SessionId::from("no-serializer");
    let attachment = attachment_message("uuid-doc", DOCUMENT_SUBTYPE, json!({"path": "a.md"}));
    let body = Message::Attachment(attachment.clone());

    assert!(
        harness
            .attachments
            .serialize_attachment(&session_id, &attachment)
            .is_err()
    );
    assert_eq!(
        harness.attachments.cached_model_message_count(&session_id),
        0_usize
    );

    // 组装请求时视图里有这条消息：没有缓存条目，也就没有东西可清理。
    let mut payload = assembly_payload(&session_id);
    payload.messages = vec![body];
    harness
        .attachments
        .collect_attachments(payload)
        .await
        .expect("the collection finishes");
    assert!(
        harness
            .attachments
            .serialize_attachment(&session_id, &attachment)
            .is_err()
    );

    // 登记之后，同一条消息按登记的服务转换。
    ContextAttachmentsApi::register_attachment_serialize_service(
        &harness.attachments,
        DOCUMENT_SUBTYPE,
        Box::new(CountingSerializer {
            calls: Arc::new(AtomicUsize::new(0_usize)),
        }),
    )
    .expect("the subtype was not registered before");
    assert!(
        harness
            .attachments
            .serialize_attachment(&session_id, &attachment)
            .is_ok()
    );
}

/// 只存在于请求里的附件消息没有 `uuid`：每条都按自己的内容转换，不进缓存，彼此不串用结果。
#[tokio::test]
async fn request_level_attachments_without_a_uuid_are_converted_each_time() {
    let harness = serializer_harness().await;
    let session_id = SessionId::from("request-level");
    ContextAttachmentsApi::register_attachment_serialize_service(
        &harness.attachments,
        DOCUMENT_SUBTYPE,
        Box::new(TextSerializer),
    )
    .expect("the subtype was not registered before");
    let first = AttachmentMessage::new(DOCUMENT_SUBTYPE, json!("first"));
    let second = AttachmentMessage::new(DOCUMENT_SUBTYPE, json!("second"));
    assert!(first.head.uuid.is_empty() && second.head.uuid.is_empty());

    let rendered = |attachment: &AttachmentMessage| {
        harness
            .attachments
            .serialize_attachment(&session_id, attachment)
            .expect("the registered serializer renders the request-level attachment")
    };
    for (attachment, expected) in [(&first, "first"), (&second, "second"), (&first, "first")] {
        assert!(
            matches!(
                rendered(attachment),
                AdapterMessage {
                    role: Role::User,
                    content: MessageContent::Text(text)
                } if text == expected
            ),
            "{expected}"
        );
    }
    assert_eq!(
        harness.attachments.cached_model_message_count(&session_id),
        0_usize
    );
}

/// 序列化服务只调用一次：同一附件再次转换直接取缓存；消息离开会话视图后缓存条目被删除，
/// 会话关闭后该会话没有任何缓存条目。
#[tokio::test]
async fn model_message_cache_follows_session_view() {
    let harness = serializer_harness().await;
    let session_id = SessionId::from("cached");
    let attachment = attachment_message("uuid-file", FILE_SUBTYPE, json!({"path": "a.rs"}));
    let body = Message::Attachment(attachment.clone());

    let first = harness
        .attachments
        .serialize_attachment(&session_id, &attachment)
        .expect("the registered serializer renders the attachment");
    let second = harness
        .attachments
        .serialize_attachment(&session_id, &attachment)
        .expect("the cached result is returned");
    for model in [first, second] {
        assert!(matches!(
            model,
            AdapterMessage {
                role: Role::User,
                content: MessageContent::Text(text)
            } if text == "rendered from metadata"
        ));
    }
    assert_eq!(harness.calls.load(Ordering::SeqCst), 1_usize);
    assert_eq!(
        harness.attachments.cached_model_message_count(&session_id),
        1_usize
    );

    // 消息仍在视图里：重新组装不清缓存，也不重新调用序列化服务。
    let mut payload = assembly_payload(&session_id);
    payload.messages = vec![body];
    harness
        .attachments
        .collect_attachments(payload)
        .await
        .expect("the collection finishes");
    assert_eq!(
        harness.attachments.cached_model_message_count(&session_id),
        1_usize
    );

    // 消息被删除后重新组装：缓存条目随之删除，再次转换要重新调用序列化服务。
    harness
        .attachments
        .collect_attachments(assembly_payload(&session_id))
        .await
        .expect("the collection finishes");
    assert_eq!(
        harness.attachments.cached_model_message_count(&session_id),
        0_usize
    );
    harness
        .attachments
        .serialize_attachment(&session_id, &attachment)
        .expect("the attachment is rendered again");
    assert_eq!(harness.calls.load(Ordering::SeqCst), 2_usize);

    // 会话关闭：该会话没有任何缓存条目。
    harness.attachments.on_session_closed(&session_id);
    assert_eq!(
        harness.attachments.cached_model_message_count(&session_id),
        0_usize
    );
}
