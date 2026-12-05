use super::*;
use context_management_contracts::session::{
    Message, MessageBlock, MessageId, MessageKind, MessageRole,
};
use core_wire::events::message::{
    AssistantMessageFinish, EventMessageCreatedProperties, EventMessageCreatedPropertiesInfo,
};
use core_wire::events::session::EventSessionCreatedProperties;
use core_wire::responses::session::Session;

fn record() -> SessionRecord {
    SessionRecord {
        directory: "D:\\work".into(),
        state: "Active".into(),
        title: Some("Receipt title".into()),
        created_at: "2026-12-05 01:02:03".into(),
        updated_at: "2026-12-05 04:05:06".into(),
    }
}

fn message(role: MessageRole, text: &str) -> Message {
    Message {
        id: MessageId("msg-1".into()),
        uuid: "uuid-1".into(),
        role,
        kind: MessageKind::Conversation,
        content: vec![MessageBlock::Text(text.into())],
        timestamp: "2026-12-05T01:02:03.500Z".into(),
        model_response_id: None,
        usage: None,
        synthesized: false,
        is_api_error: false,
        stop_reason: None,
    }
}

#[test]
fn session_info_only_carries_fields_with_a_source_and_decodes_as_the_core_wire_session() {
    let info = session_info("s1", &record(), "Fix login").unwrap();
    // 结果能按 `core-wire` 的类型解码：必填字段齐全，没有类型定义之外的字段。
    let event: EventSessionCreatedProperties =
        serde_json::from_value(serde_json::json!({ "sessionID": "s1", "info": info.clone() }))
            .unwrap();
    let Session {
        id,
        slug,
        project_id,
        directory,
        title,
        version,
        time,
        parent_id,
        model,
        ..
    } = event.info;
    assert_eq!(id, "s1");
    assert_eq!(directory, "D:\\work");
    assert_eq!(title, "Fix login");
    assert_eq!(project_id, "default");
    assert_eq!(slug, "fix-login");
    assert_eq!(version, env!("CARGO_PKG_VERSION"));
    assert_eq!(time.created, 1_796_432_523.0);
    assert_eq!(time.updated, Some(1_796_443_506.0));
    assert_eq!((time.compacting, time.archived), (None, None));
    assert_eq!((parent_id, model), (None, None));
    // 只带有来源的字段，其余交给客户端按缺省处理。
    let keys: Vec<&str> = info
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "directory",
            "id",
            "projectID",
            "slug",
            "time",
            "title",
            "version"
        ]
    );
}

#[test]
fn slug_comes_from_the_title_and_is_empty_when_nothing_is_usable() {
    assert_eq!(slug("Fix login"), Some("fix-login".into()));
    assert_eq!(slug("  Fix   LOGIN  "), Some("fix-login".into()));
    // 标点只起分隔作用：默认标题的短标识是 `session`。
    assert_eq!(slug("(session)"), Some("session".into()));
    assert_eq!(slug("修复登录"), None);
    assert_eq!(
        session_info("s1", &record(), "修复登录")
            .unwrap()
            .as_object()
            .unwrap()["slug"],
        "s1",
        "a title without ASCII letters or digits falls back to the session id"
    );
}

#[test]
fn message_info_maps_roles_onto_the_core_wire_message_types() {
    let model = ModelRef {
        provider_id: "openai".into(),
        model_id: "gpt".into(),
    };
    let decode = |value: serde_json::Value| {
        serde_json::from_value::<EventMessageCreatedProperties>(
            serde_json::json!({ "sessionID": "s1", "info": value }),
        )
        .unwrap()
        .info
    };

    // user：模型与接入标识取会话当前的模型选择。
    let user = decode(
        message_info(&message(MessageRole::User, "hi"), "s1", Some(&model))
            .unwrap()
            .unwrap(),
    );
    let EventMessageCreatedPropertiesInfo::UserMessage(user) = user else {
        panic!("a user message maps onto UserMessage");
    };
    assert_eq!(user.id, "msg-1");
    assert_eq!(user.session_id, "s1");
    assert_eq!(
        (user.model_id.as_str(), user.provider_id.as_str()),
        ("gpt", "openai")
    );
    assert_eq!(user.time.created, 1_796_432_523.5);

    // 会话没有模型选择时，必填字段留空而不是编造一个值。
    let bare = decode(
        message_info(&message(MessageRole::User, "hi"), "s1", None)
            .unwrap()
            .unwrap(),
    );
    let EventMessageCreatedPropertiesInfo::UserMessage(bare) = bare else {
        panic!("a user message maps onto UserMessage");
    };
    assert!(
        bare.model_id.is_empty() && bare.provider_id.is_empty() && bare.agent.is_empty(),
        "model, provider and agent are left empty rather than invented"
    );

    // 工具结果在转录里按 user 消息保存，这里同样归入 user。
    assert!(matches!(
        decode(
            message_info(&message(MessageRole::Tool, "{}"), "s1", None)
                .unwrap()
                .unwrap()
        ),
        EventMessageCreatedPropertiesInfo::UserMessage(_)
    ));

    // assistant：带 token 用量与结束原因；API 出错的消息带 error。
    let mut reply = message(MessageRole::Assistant, "done");
    reply.usage = Some(NormalizedTokenUsage {
        input_tokens: 10,
        output_tokens: 5,
        cache_creation_input_tokens: 1,
        cache_read_input_tokens: 2,
    });
    reply.stop_reason = Some("end_turn".into());
    let EventMessageCreatedPropertiesInfo::AssistantMessage(reply_info) =
        decode(message_info(&reply, "s1", Some(&model)).unwrap().unwrap())
    else {
        panic!("an assistant message maps onto AssistantMessage");
    };
    assert_eq!(reply_info.id, "msg-1");
    assert_eq!(
        reply_info
            .tokens
            .as_ref()
            .and_then(|tokens| tokens["input"].as_f64()),
        Some(10.0)
    );
    assert_eq!(
        reply_info
            .tokens
            .as_ref()
            .and_then(|tokens| tokens["cacheRead"].as_f64()),
        Some(2.0)
    );
    assert_eq!(reply_info.finish, Some(AssistantMessageFinish::Completed));
    assert_eq!(reply_info.model_id, None);
    assert!(reply_info.error.is_none());

    let mut failed = message(MessageRole::Assistant, "boom");
    failed.is_api_error = true;
    let EventMessageCreatedPropertiesInfo::AssistantMessage(failed_info) =
        decode(message_info(&failed, "s1", None).unwrap().unwrap())
    else {
        panic!("an assistant message maps onto AssistantMessage");
    };
    assert_eq!(
        failed_info
            .error
            .as_ref()
            .map(|error| error.message.as_str()),
        Some("boom")
    );
    assert_eq!(failed_info.finish, Some(AssistantMessageFinish::Error));

    // system 角色在 `core-wire` 里没有对应的消息类型：不产生 `info`。
    assert_eq!(
        message_info(&message(MessageRole::System, "compact"), "s1", None).unwrap(),
        None
    );
}

#[test]
fn epoch_seconds_reads_sqlite_timestamps_as_utc() {
    assert_eq!(epoch_seconds("1970-01-01 00:00:00"), Some(0.0));
    assert_eq!(epoch_seconds("2026-12-05 01:02:03"), Some(1_796_432_523.0));
    assert_eq!(epoch_seconds("2026-12-05T01:02:03"), None);
    assert_eq!(epoch_seconds("not a timestamp"), None);
}
