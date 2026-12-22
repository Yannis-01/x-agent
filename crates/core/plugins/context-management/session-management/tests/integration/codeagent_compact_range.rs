//! `compact-range` 的端到端行为：消息 id 标签、guidance 段进入模型请求，关闭或未挂载时不出现。

use crate::support;

use std::sync::Arc;

use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::plugin::codeagent::compact_range::{
    CompactRangeConfig, CompactRangePlugin,
};
use codeagent_plugin_session_management::plugin::codeagent::context::{
    ContextPlugin, ContextPluginConfig,
};
use context_management_contracts::QuerySource;
use context_management_contracts::context::service::ContextService;
use context_management_contracts::session::{
    ConversationMessage, ConversationMessageExt, Message, MessageBlock, MessageHead,
    MessageHeadExt, MessageId,
};
use cordis_plugin_sdk::{Context, Runtime};
use core_contracts::{ModelRef, SessionId};
use support::prompt::{FakePrompt, FakePromptPlugin};

/// 一条带固定 id 的文本会话消息。
fn conversation(id: &str, wrap: fn(ConversationMessage) -> Message, text: &str) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::Text {
        text: text.to_owned(),
    }]);
    body.head = MessageHead {
        id: MessageId(id.to_owned()),
        ..MessageHead::new()
    };
    wrap(body)
}

fn model() -> ModelRef {
    support::model_ref("test-model")
}

fn query_source() -> QuerySource {
    QuerySource("repl_main_thread".into())
}

/// 挂载假会话与假提示词；`compact-range` 按传入配置决定是否挂载。
async fn mounted(
    with_compact_range: Option<bool>,
) -> (
    Runtime,
    Context,
    Arc<ContextService>,
    FakePrompt,
    Arc<support::FakeSession>,
) {
    let (runtime, root) = support::runtime();
    let fake = Arc::new(support::FakeSession::new());
    let session_id = SessionId::from("s1");
    fake.register(&session_id);
    fake.set_messages(vec![
        conversation("m1", Message::User, "hello"),
        conversation("m2", Message::Assistant, "world"),
    ]);
    let prompt = FakePrompt::new("SYS");
    root.plugin(support::FakeSessionPlugin, Arc::clone(&fake))
        .await
        .unwrap();
    root.plugin(FakePromptPlugin, prompt.clone()).await.unwrap();
    root.plugin(ContextPlugin, ContextPluginConfig::default())
        .await
        .unwrap();
    if let Some(enabled) = with_compact_range {
        root.plugin(CompactRangePlugin, CompactRangeConfig::explicit(enabled))
            .await
            .unwrap();
    }
    let context = root.service_snapshot::<ContextService>().unwrap();
    (runtime, root, context, prompt, fake)
}

/// UT for id 注入：每个 user / assistant 消息尾部带 `msg-N` 标签，编号按出现顺序。
#[tokio::test]
async fn request_messages_carry_message_id_tags() {
    let (_runtime, _root, context, _prompt, _fake) = mounted(Some(true)).await;
    let session_id = SessionId::from("s1");
    let handle = context
        .api
        .create_session_context(&session_id)
        .await
        .unwrap();

    let request = handle
        .get_request_context(&session_id, None, model(), query_source(), None)
        .await
        .unwrap();

    let expected = [
        model_access_contracts::inference::MessageContent::Text(
            "hello\n<message-id>msg-1</message-id>".to_owned(),
        ),
        model_access_contracts::inference::MessageContent::Text(
            "world\n<message-id>msg-2</message-id>".to_owned(),
        ),
    ];
    assert_eq!(request.messages.len(), 2);
    assert_eq!(request.messages[0].content, expected[0]);
    assert_eq!(request.messages[1].content, expected[1]);
}

/// UT for 幂等：连续组装两次，同一标识只出现一个标签。
#[tokio::test]
async fn repeated_requests_do_not_duplicate_tags() {
    let (_runtime, _root, context, _prompt, _fake) = mounted(Some(true)).await;
    let session_id = SessionId::from("s1");
    let handle = context
        .api
        .create_session_context(&session_id)
        .await
        .unwrap();

    for _ in 0..2 {
        let request = handle
            .get_request_context(&session_id, None, model(), query_source(), None)
            .await
            .unwrap();
        let rendered = format!("{:?}", request.messages[0].content);
        assert_eq!(
            rendered.matches("<message-id>msg-1</message-id>").count(),
            1
        );
    }
}

/// UT for guidance：开启时向提示词服务注册说明段，并出现在系统提示里。
#[tokio::test]
async fn guidance_section_is_registered_and_rendered() {
    let (_runtime, _root, context, prompt, _fake) = mounted(Some(true)).await;
    let session_id = SessionId::from("s1");
    let handle = context
        .api
        .create_session_context(&session_id)
        .await
        .unwrap();

    let request = handle
        .get_request_context(&session_id, None, model(), query_source(), None)
        .await
        .unwrap();

    assert_eq!(prompt.registered_sections(), ["compress_range_guidance"]);
    assert!(
        request
            .system
            .iter()
            .any(|block| block.text.contains("range-compress")),
        "guidance must reach the system prompt"
    );
}

/// UT for 关闭：开关关闭时不注入标签、不注册 guidance。
#[tokio::test]
async fn disabled_switch_keeps_requests_plain() {
    let (_runtime, _root, context, prompt, _fake) = mounted(Some(false)).await;
    let session_id = SessionId::from("s1");
    let handle = context
        .api
        .create_session_context(&session_id)
        .await
        .unwrap();

    let request = handle
        .get_request_context(&session_id, None, model(), query_source(), None)
        .await
        .unwrap();

    assert!(prompt.registered_sections().is_empty());
    assert_eq!(
        request.messages[0].content,
        model_access_contracts::inference::MessageContent::Text("hello".to_owned())
    );
}

/// UT for 未挂载：不登记适配器时请求与引入 hook 前逐字一致。
#[tokio::test]
async fn request_messages_stay_plain_without_compact_range() {
    let (_runtime, _root, context, _prompt, _fake) = mounted(None).await;
    let session_id = SessionId::from("s1");
    let handle = context
        .api
        .create_session_context(&session_id)
        .await
        .unwrap();

    let request = handle
        .get_request_context(&session_id, None, model(), query_source(), None)
        .await
        .unwrap();

    assert_eq!(
        request.messages[0].content,
        model_access_contracts::inference::MessageContent::Text("hello".to_owned())
    );
}
