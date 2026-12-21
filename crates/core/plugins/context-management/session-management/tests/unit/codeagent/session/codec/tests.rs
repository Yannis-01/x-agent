use super::*;
use crate::codeagent::transcript::{entry_value, with_entry_envelope};
use crate::support;
use context_management_contracts::ToolCallId;
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::PartKind;
use context_management_contracts::session::{AttachmentMessageExt, ConversationMessageExt};
use context_management_contracts::transcript::transcript::OperationKind;

/// 与写入路径一致地把消息条目摊平成盘上条形：消息协议编码 + 会话归属信封 + 后端补的 `uuid`。
fn disk_entry_of(message: &Message) -> EntryValue {
    let mut entry = entry_value(EntryInput::TranscriptMessage(Box::new(message_entry(
        message,
        Path::new("/w"),
    ))));
    let fields = entry.as_object_mut().expect("entry is an object");
    fields
        .entry("uuid".to_owned())
        .or_insert_with(|| Value::String("generated".into()));
    with_entry_envelope(&SessionId::from("s"), entry)
}

/// 非消息条目（init 等）的落盘形态：契约序列化后剥掉顶层 null，再补会话归属。
fn disk_entry<T: serde::Serialize>(input: &T) -> EntryValue {
    let entry = serde_json::to_value(input).expect("entry input serializes");
    let mut fields = entry.as_object().cloned().expect("entry is an object");
    fields.retain(|_, value| !value.is_null());
    fields
        .entry("uuid".to_owned())
        .or_insert_with(|| Value::String("generated".into()));
    with_entry_envelope(&SessionId::from("s"), Value::Object(fields))
}

/// 转录层写入 init 条目时补上的类别标签（见 `transcript::tagged_kind`）。
fn init_disk_entry(input: &SessionInitEntryInput) -> EntryValue {
    let mut disk = disk_entry(input);
    disk["type"] = "system".into();
    disk["subtype"] = INIT_SUBTYPE.into();
    disk
}

fn projected_message(entry: &EntryValue) -> Message {
    let Projected::Message(message) = project(entry) else {
        panic!("entry must project to a message: {entry}");
    };
    message
}

fn message_json(message: &Message) -> Value {
    entry_value(EntryInput::TranscriptMessage(Box::new(message_entry(
        message,
        Path::new("/w"),
    ))))
}

#[test]
fn conversation_message_round_trips_through_the_transcript_entry() {
    let message = support::sample_message();

    let back = projected_message(&disk_entry_of(&message));

    let body = match &back {
        Message::Assistant(body) => body,
        other => panic!("assistant message expected, got {other:?}"),
    };
    assert_eq!(back.head().id, message.head().id);
    assert_eq!(back.head().uuid, message.head().uuid);
    assert_eq!(back.head().timestamp, "2026-12-01T00:00:00.000Z");
    assert_eq!(body.content.len(), 4);
    assert_eq!(body.usage, message.conversation().unwrap().usage);
    assert_eq!(body.stop_reason.as_deref(), Some("end_turn"));
    assert!(back.head().is_persist && !back.head().is_mute);
}

#[test]
fn compact_summary_marker_is_written_at_the_entry_top_level() {
    let mut message = support::sample_message();
    message
        .head_mut()
        .meta
        .insert("isCompactSummary".into(), Value::Bool(true));

    let json = message_json(&message);
    assert_eq!(json["message"]["metadata"]["isCompactSummary"], true);
    assert!(json.get("isCompactSummary").is_none(), "{json}");

    let back = projected_message(&disk_entry_of(&message));
    assert_eq!(
        back.head().meta.get("isCompactSummary"),
        Some(&Value::Bool(true))
    );
}

#[test]
fn tool_message_is_stored_as_a_user_entry_with_a_tool_result() {
    let tool = Message::Tool(ConversationMessage::new(vec![MessageBlock::ToolResult {
        tool_use_id: ToolCallId::new("t"),
        content: serde_json::json!({"ok": true}),
        is_error: true,
    }]));

    let json = message_json(&tool);
    assert_eq!(json["type"], "user", "{json}");
    assert_eq!(json["message"]["role"], "user", "{json}");
    assert_eq!(
        json["message"]["content"],
        serde_json::json!([
            {"type": "tool_result", "tool_use_id": "t", "content": {"ok": true}, "is_error": true}
        ])
    );
    assert!(matches!(
        projected_message(&disk_entry_of(&tool)),
        Message::Tool(_)
    ));
}

#[test]
fn command_subtype_is_stored_at_the_entry_top_level() {
    let mut message = support::user_message("msg-3", "/help");
    message.conversation_mut().unwrap().subtype = Some("command".into());

    let json = message_json(&message);
    assert_eq!(json["type"], "user");
    assert_eq!(json["subtype"], "command");

    let back = projected_message(&disk_entry_of(&message));
    assert_eq!(
        back.conversation().unwrap().subtype.as_deref(),
        Some("command")
    );
}

#[test]
fn compact_boundary_is_stored_as_a_system_entry_with_a_boundary_subtype() {
    let message = support::compact_boundary("compact-boundary-op-1");

    let json = message_json(&message);
    assert_eq!(json["type"], "system");
    assert_eq!(json["subtype"], "compact_boundary");
    assert_eq!(json["message"]["content"], serde_json::json!([]));

    let back = projected_message(&disk_entry_of(&message));
    assert!(matches!(back, Message::CompactBoundary(_)));
    assert_eq!(back.head().id, MessageId("compact-boundary-op-1".into()));
}

#[test]
fn attachment_is_stored_as_metadata_once() {
    let content = serde_json::json!({"text": "turn left", "level": 2});
    let attachment = Message::Attachment(AttachmentMessage::new("steer", content.clone()));

    let json = message_json(&attachment);
    assert_eq!(json["type"], "attachment");
    assert_eq!(json["message"]["type"], "steer");
    assert_eq!(json["message"]["content"], content);
    assert!(json.get("subtype").is_none(), "{json}");
    assert!(json.get("content").is_none(), "{json}");

    let back = projected_message(&disk_entry_of(&attachment));
    let body = match back.provider() {
        Some(body) => body,
        None => panic!("attachment message expected, got {back:?}"),
    };
    assert_eq!(body.subtype, "steer");
    assert_eq!(body.content, content);
    assert!(back.blocks().is_empty());
}

#[test]
fn metadata_change_attachment_is_not_projected_as_a_message() {
    let entry = serde_json::json!({
        "type": "attachment",
        "subtype": "metadata-change/cwd",
        "isMute": true,
        "plugin_name": "session-meta-cwd",
        "name": "cwd",
        "value": "/w",
        "deleted": false,
        "source": "set",
        "metadata_projection_revision": 1,
    });
    assert!(matches!(project(&entry), Projected::Other));
}

#[test]
fn cwd_metadata_reads_only_the_attachment_shape() {
    let current = serde_json::json!({
        "type": "attachment",
        "subtype": "metadata-change/cwd",
        "isMute": true,
        "plugin_name": CWD_META_PLUGIN,
        "name": CWD_META_FIELD,
        "value": "/after-cd",
        "deleted": false,
        "source": "set",
        "metadata_projection_revision": 1,
    });
    assert_eq!(
        cwd_meta_change(&current),
        CwdMetaChange::Set(PathBuf::from("/after-cd"))
    );

    let removed = serde_json::json!({
        "type": "attachment",
        "subtype": "metadata-change/cwd",
        "plugin_name": CWD_META_PLUGIN,
        "name": CWD_META_FIELD,
        "value": null,
        "deleted": true,
        "source": "delete",
    });
    assert_eq!(cwd_meta_change(&removed), CwdMetaChange::Cleared);

    let legacy = serde_json::json!({
        "type": "system",
        "subtype": "metadata_changed",
        "plugin_name": CWD_META_PLUGIN,
        "name": CWD_META_FIELD,
        "value": "/old",
    });
    assert_eq!(cwd_meta_change(&legacy), CwdMetaChange::NotCwd);
}

/// 附件的界面片段类型随条目落盘在顶层的 `partKind`，还原后回到消息上；没有片段类型时字段省略。
#[test]
fn attachment_keeps_its_part_kind_on_disk() {
    let attachment = Message::Attachment(AttachmentMessage {
        part_kind: Some(PartKind::File),
        ..AttachmentMessage::new("steer", json!({"name": "a.txt"}))
    });

    let json = message_json(&attachment);
    assert_eq!(json["message"]["partKind"], "file");

    let back = projected_message(&disk_entry_of(&attachment));
    assert_eq!(
        back.provider().map(|body| body.part_kind),
        Some(Some(PartKind::File))
    );

    let hidden = Message::Attachment(AttachmentMessage::new("steer", json!("继续")));
    let json = message_json(&hidden);
    assert!(json["message"].get("partKind").is_none(), "{json}");
    let back = projected_message(&disk_entry_of(&hidden));
    assert_eq!(back.provider().map(|body| body.part_kind), Some(None));
}

#[test]
fn extension_is_stored_as_its_own_type() {
    let extension = Message::Extension(AttachmentMessage::new("note", serde_json::json!([1, 2])));

    let json = message_json(&extension);
    assert_eq!(json["type"], "extension");
    assert_eq!(json["message"]["type"], "note");
    assert_eq!(json["message"]["content"], serde_json::json!([1, 2]));

    let back = projected_message(&disk_entry_of(&extension));
    assert!(matches!(back, Message::Extension(_)));
}

#[test]
fn init_entry_is_a_standalone_entry_and_round_trips() {
    let entry = init_entry(
        &SessionId::from("s"),
        Path::new("/w"),
        PermissionMode::Auto,
        Some(&WorkspaceId::from("ws")),
        Some(&SessionId::from("p")),
        Some(ParentType::ForkRoot),
        "2026-12-01T00:00:00.000Z",
    );
    let EntryInput::SessionInit(input) = entry else {
        panic!("init is a standalone entry");
    };

    let json = serde_json::to_value(&input).expect("init entry serializes");
    assert_eq!(
        json,
        serde_json::json!({
            "uuid": null,
            "timestamp": "2026-12-01T00:00:00.000Z",
            "isSidechain": false,
            "cwd": "/w",
            "userType": "external",
            "version": APP_VERSION,
            "permissionMode": "auto",
            "workspaceId": "ws",
            "parentSessionId": "p",
            "parentType": "fork_root",
        })
    );

    let disk = init_disk_entry(&input);
    let Projected::Init(info) = project(&disk) else {
        panic!("init entry must project to init");
    };
    assert_eq!(info.cwd, Path::new("/w"));
    assert_eq!(info.permission_mode, Some(PermissionMode::Auto));
    assert_eq!(info.workspace_id, Some(WorkspaceId::from("ws")));
    assert_eq!(info.parent_session_id, Some(SessionId::from("p")));
    assert_eq!(info.parent_type, Some(ParentType::ForkRoot));
    assert_eq!(info.version.as_deref(), Some(APP_VERSION));
}

#[test]
fn init_entry_without_optional_fields_restores_none() {
    let entry = init_entry(
        &SessionId::from("s"),
        Path::new("/w"),
        PermissionMode::Default,
        None,
        None,
        None,
        "2026-12-01T00:00:00.000Z",
    );
    let EntryInput::SessionInit(input) = entry else {
        panic!("init is a standalone entry");
    };
    let json = serde_json::to_value(&input).expect("init entry serializes");
    assert_eq!(json["permissionMode"], "default");
    assert_eq!(json["workspaceId"], Value::Null);
    assert_eq!(json["parentSessionId"], Value::Null);
    assert_eq!(json["parentType"], Value::Null);

    let disk = init_disk_entry(&input);
    let Projected::Init(info) = project(&disk) else {
        panic!("init entry must project to init");
    };
    assert_eq!(info.permission_mode, Some(PermissionMode::Default));
    assert!(info.workspace_id.is_none() && info.parent_session_id.is_none());
    assert_eq!(
        info.parent_type, None,
        "旧数据没有 parentType 时按「未记录」处理"
    );
}

#[test]
fn operation_entry_carries_its_kind_and_persisted_range() {
    let entry = op_entry(
        OperationKind::Replace,
        Some("from".into()),
        Some("to".into()),
        None,
        Vec::new(),
        Path::new("/w"),
        "t",
    );
    let EntryInput::TranscriptMessage(input) = entry else {
        panic!("operation entries are transcript messages");
    };
    let json = serde_json::to_value(&*input).expect("operation entry serializes");
    assert_eq!(json["type"], "operation");
    assert_eq!(json["subtype"], "replace");
    assert_eq!(json["from"], "from");
    assert_eq!(json["to"], "to");
    assert!(json.get("anchor").is_none());
    assert!(json.get("with").is_none());
}

#[test]
fn entry_without_optional_fields_projects_its_content() {
    let entry = serde_json::json!({
        "type": "user",
        "uuid": "u1",
        "timestamp": "t",
        "message": {"id": "msg-1", "role": "user", "content": "hi"},
    });
    let message = projected_message(&entry);
    assert!(matches!(message, Message::User(_)));
    assert_eq!(message.head().id, MessageId("msg-1".into()));
    assert_eq!(message.head().uuid, "u1");
    let [MessageBlock::Text { text }] = message.blocks() else {
        panic!("one text block expected: {:?}", message.blocks());
    };
    assert_eq!(text, "hi");
}

#[test]
fn entries_without_a_message_body_are_not_messages() {
    for entry in [
        serde_json::json!({"type": "system", "subtype": "revert_boundary"}),
        serde_json::json!({"type": "user"}),
        serde_json::json!({"type": "attachment", "subtype": "steer"}),
        serde_json::json!({"type": "extension", "content": {"x": 1}}),
        serde_json::json!({"type": "custom-title", "customTitle": "x"}),
    ] {
        assert!(
            matches!(project(&entry), Projected::Other),
            "entry must not project to a message: {entry}"
        );
    }
}

#[test]
fn extension_metadata_returns_to_the_message_head() {
    let entry = serde_json::json!({
        "type": "user",
        "uuid": "u4",
        "timestamp": "t",
        "cwd": "/w",
        "message": {"id": "msg-5", "role": "user", "content": []},
        "agentInterrupted": "user",
    });
    let message = projected_message(&entry);
    assert_eq!(
        message.head().meta.get("agentInterrupted"),
        Some(&Value::String("user".into()))
    );
}

#[test]
fn entry_pins_top_level_keys_and_every_part_encoding() {
    let mut message = support::sample_message();
    {
        let Message::Assistant(body) = &mut message else {
            panic!("sample message is an assistant message");
        };
        body.content.extend([
            MessageBlock::Image {
                value: serde_json::json!({"source": "a"}),
            },
            MessageBlock::Document {
                value: serde_json::json!({"title": "d"}),
            },
        ]);
        body.model_response_id = Some("resp_1".into());
        body.synthesized = true;
        body.is_api_error = true;
    }

    let entry = message_json(&message);
    assert_eq!(entry["type"], "assistant");
    assert_eq!(entry["uuid"], "11111111-1111-4111-8111-111111111111");
    assert_eq!(entry["timestamp"], "2026-12-01T00:00:00.000Z");
    assert_eq!(entry["isSidechain"], false);
    assert_eq!(entry["cwd"], "/w");
    assert_eq!(entry["userType"], "external");
    assert_eq!(entry["version"], APP_VERSION);
    assert_eq!(entry["isMeta"], Value::Null);
    assert_eq!(
        entry["message"],
        serde_json::json!({
            "id": "msg-1",
            "type": "message",
            "role": "assistant",
            "content": [
                {"type": "text", "text": "hello"},
                {"type": "thinking", "thinking": "plan"},
                {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "ls"}},
                {"type": "tool_result", "tool_use_id": "toolu_1", "content": {"ok": true}},
                {"type": "image", "value": {"source": "a"}},
                {"type": "document", "value": {"title": "d"}},
            ],
            "modelResponseId": "resp_1",
            "usage": {
                "input_tokens": 1,
                "output_tokens": 2,
                "cache_creation_input_tokens": 3,
                "cache_read_input_tokens": 4,
            },
            "synthesized": true,
            "isApiError": true,
            "stopReason": "end_turn",
        })
    );
}

#[test]
fn user_message_body_carries_only_protocol_fields() {
    let message = support::user_message("msg-2", "hi");

    let entry = message_json(&message);
    assert_eq!(entry["type"], "user");
    assert_eq!(
        entry["message"],
        serde_json::json!({
            "id": "msg-2",
            "role": "user",
            "content": "hi",
        })
    );

    let back = projected_message(&disk_entry_of(&message));
    let body = back.conversation().unwrap();
    assert_eq!(
        (
            body.model_response_id.clone(),
            body.usage,
            body.stop_reason.clone()
        ),
        (None, None, None)
    );
    assert!(!body.synthesized && !body.is_api_error);
}

#[test]
fn render_message_pins_the_export_text_format() {
    let text = render_message(&support::sample_message());
    assert!(text.starts_with("## [2026-12-01T00:00:00.000Z] assistant (msg-1)\nhello\n"));
    assert!(text.contains("\n[thinking] plan\n"));
    assert!(text.contains("\n→ Bash {\"command\":\"ls\"}\n"));
    assert!(text.ends_with("\n← {\"ok\":true}\n"));

    let attachment = support::text_attachment("steer", "turn left");
    assert_eq!(
        render_message(&attachment),
        "## [] attachment (attachment-steer)\n[attachment steer] \"turn left\"\n"
    );
}

/// 助手消息记录产出它的提供方与模型：两个标识单独成字段，其余扩展属性收进 `metadata`，
/// 都不再平铺在条目顶层；读回时一并回到消息头元数据。
#[test]
fn assistant_message_records_its_model_and_extra_metadata() {
    let mut message = support::sample_message();
    {
        let Message::Assistant(body) = &mut message else {
            panic!("sample message is an assistant message");
        };
        body.head
            .meta
            .insert("providerId".into(), Value::String("zhipu".into()));
        body.head
            .meta
            .insert("modelId".into(), Value::String("glm-5".into()));
        body.head
            .meta
            .insert("gitBranch".into(), Value::String("main".into()));
    }

    let json = message_json(&message);
    assert_eq!(json["message"]["providerId"], "zhipu", "{json}");
    assert_eq!(json["message"]["modelId"], "glm-5", "{json}");
    assert_eq!(json["message"]["metadata"]["gitBranch"], "main", "{json}");
    assert!(json.get("providerId").is_none(), "{json}");
    assert!(json.get("modelId").is_none(), "{json}");
    assert!(json.get("gitBranch").is_none(), "{json}");

    let back = projected_message(&disk_entry_of(&message));
    let meta = &back.head().meta;
    assert_eq!(meta.get("providerId"), Some(&Value::String("zhipu".into())));
    assert_eq!(meta.get("modelId"), Some(&Value::String("glm-5".into())));
    assert_eq!(meta.get("gitBranch"), Some(&Value::String("main".into())));
    let mut disk = disk_entry_of(&message);
    disk["message"]["metadata"]["version"] = json!("provider-version");
    let restored = projected_message(&disk);
    assert_eq!(
        restored.head().meta.get("version"),
        Some(&json!("provider-version"))
    );
}

/// `isUserPrompt` 由产生方写在消息头元数据里，随条目顶层落盘；编码不从内容推断。
#[test]
fn user_prompt_flag_comes_from_the_message_metadata() {
    let mut prompt = support::user_message("msg-1", "你好");
    prompt
        .conversation_mut()
        .unwrap()
        .head
        .meta
        .insert("isUserPrompt".into(), Value::Bool(true));
    let json = message_json(&prompt);
    assert_eq!(json["isUserPrompt"], true, "{json}");

    // 没有标记的消息（合成通知、命令、hook 注入）不写该字段，编码器不猜。
    let plain = support::user_message("msg-2", "轮间通知");
    let json = message_json(&plain);
    assert!(json.get("isUserPrompt").is_none(), "{json}");

    // 读回时收回消息头元数据，再次写出的形态不变。
    let back = projected_message(&disk_entry_of(&prompt));
    assert_eq!(
        back.head().meta.get("isUserPrompt"),
        Some(&Value::Bool(true))
    );
}

#[test]
fn reopening_a_transcript_keeps_message_metadata_independent_of_chain_fields() {
    for mut message in [
        support::user_message("submission", "input"),
        Message::System(ConversationMessage::new(vec![MessageBlock::Text {
            text: "notice".into(),
        }])),
        Message::Attachment(AttachmentMessage::new("date_change", json!("date"))),
        Message::Extension(AttachmentMessage::new("note", json!({"content":"example"}))),
    ] {
        message
            .head_mut()
            .meta
            .insert("custom".into(), json!({"version":3, "cwd":"nested"}));
        message.head_mut().is_mute = true;
        let mut disk = disk_entry_of(&message);
        disk["parentUuid"] = json!("prev");
        disk["logicalParentUuid"] = json!("anchor");
        disk["format"] = json!(2);
        let back = projected_message(&disk);
        assert_eq!(back.head().meta, message.head().meta);
        assert!(back.head().is_mute);
    }
}

#[test]
fn placeholder_titles_degrade_in_the_fallback_chain() {
    assert!(is_placeholder_title("TUI session: foo"));
    assert!(is_placeholder_title("  "));
    assert!(!is_placeholder_title("Fix login"));
}

/// 升级前写出的内容块以 `type` 判别：读侧按同样的字段解析，读不出的块（例如旧的附件块）跳过。

/// 升级前写出的 init 记录：`isMeta` 为真、会话上下文在 `message` 里，读作 init 记录；
/// 新格式的 init 记录不算旧写法。
#[test]
fn init_record_written_before_this_change_is_read() {
    let entry = serde_json::json!({
        "type": "system",
        "isMeta": true,
        "cwd": "/w",
        "uuid": "u1",
        "timestamp": "t",
        "message": {
            "role": "system",
            "subtype": "init",
            "cwd": "/w",
            "permissionMode": "plan",
            "sessionId": "s",
            "parentSessionId": null,
            "parentType": "parent",
            "workspaceId": "team-a",
            "version": "0.1.0",
        },
    });
    let Projected::Init(info) = project(&entry) else {
        panic!("the legacy init record is an init entry: {entry}");
    };
    assert_eq!(info.cwd, Path::new("/w"));
    assert_eq!(
        info.permission_mode,
        Some(parse_permission_mode("plan").unwrap())
    );
    assert_eq!(info.workspace_id, Some(WorkspaceId::from("team-a")));
    assert_eq!(info.parent_type, Some(ParentType::Parent));
    assert!(is_legacy_init(&entry));

    let current = init_disk_entry(&SessionInitEntryInput::new(
        chain_input(None, "t", Path::new("/w")),
        None,
        None,
        None,
        None,
    ));
    assert!(!is_legacy_init(&current));
}

/// 附件的消息标识写在条目顶层的 `messageId`，还原后回到消息头，不进入扩展元数据。
#[test]
fn attachment_message_id_is_stored_with_the_entry() {
    let mut attachment = Message::Attachment(AttachmentMessage::text("steer", "继续"));
    attachment.head_mut().id = MessageId("msg-2".into());
    let disk = disk_entry_of(&attachment);
    assert_eq!(disk["message"]["messageId"], "msg-2");
    let back = projected_message(&disk);
    assert_eq!(back.head().id, MessageId("msg-2".into()));
    assert_eq!(back.head().meta.get("messageId"), None);
}

/// system 消息的来源细分写在条目顶层的 `subtype`；保留值不作为来源细分写入。
#[test]
fn system_message_keeps_its_subtype() {
    let mut system = Message::System(ConversationMessage::new(Vec::new()));
    system.conversation_mut().unwrap().subtype = Some(HOOK_RESULT_SUBTYPE.to_owned());
    let disk = disk_entry_of(&system);
    assert_eq!(disk["subtype"], HOOK_RESULT_SUBTYPE);
    let back = projected_message(&disk);
    assert!(
        matches!(&back, Message::System(body) if body.subtype.as_deref() == Some(HOOK_RESULT_SUBTYPE)),
        "{back:?}"
    );

    system.conversation_mut().unwrap().subtype = Some(INIT_SUBTYPE.to_owned());
    let disk = disk_entry_of(&system);
    assert!(disk.get("subtype").is_none(), "{disk}");
}

// 静音标记（`is_mute`）的落盘与恢复：顶层字段名、不落进信封、不进扩展元数据、兼容外部蛇形写法。

#[test]
fn muted_message_is_marked_at_the_entry_top_level() {
    let mut muted = support::user_message("msg-quiet", "task notice");
    muted.head_mut().is_mute = true;

    let json = message_json(&muted);
    assert_eq!(json[MUTE], true, "{json}");
    assert!(
        json["message"].get(MUTE).is_none(),
        "静音标记只在条目顶层，不写进信封：{json}"
    );

    // 非静音条目与既有转录逐字一致：不写该键。
    let plain = support::user_message("msg-loud", "hi");
    let plain_json = message_json(&plain);
    assert!(plain_json.get(MUTE).is_none(), "{plain_json}");
    assert!(plain_json.get(MUTE_SNAKE).is_none(), "{plain_json}");
}

#[test]
fn mute_round_trips_and_stays_out_of_the_message_meta() {
    let mut muted = support::user_message("msg-quiet", "task notice");
    muted.head_mut().is_mute = true;

    let back = projected_message(&disk_entry_of(&muted));
    assert!(back.head().is_mute);
    // 静音标记是结构字段：不得被当成扩展元数据收回消息头。
    assert!(
        !back.head().meta.contains_key(MUTE),
        "{:?}",
        back.head().meta
    );

    let plain = support::user_message("msg-loud", "hi");
    assert!(!projected_message(&disk_entry_of(&plain)).head().is_mute);
}

#[test]
fn a_muted_attachment_keeps_its_marker() {
    let mut muted = support::text_attachment("task.notification", "[task.notification] done");
    muted.head_mut().is_mute = true;

    let json = message_json(&muted);
    assert_eq!(json["type"], "attachment", "{json}");
    assert_eq!(json[MUTE], true, "{json}");

    let back = projected_message(&disk_entry_of(&muted));
    assert!(back.head().is_mute);
    assert!(
        matches!(&back, Message::Attachment(_)),
        "附件条目的类别不受静音标记影响：{back:?}"
    );
}

#[test]
fn foreign_snake_case_mute_flag_is_honored() {
    let mut entry = disk_entry_of(&support::user_message("msg-1", "hi"));
    entry[MUTE_SNAKE] = Value::Bool(true);

    let back = projected_message(&entry);
    assert!(back.head().is_mute);
    assert!(
        !back.head().meta.contains_key(MUTE_SNAKE),
        "{:?}",
        back.head().meta
    );
}

fn assert_fast_projection_matches_serde(entry: &Value) {
    assert!(
        super::fast::fast_project(entry).is_some(),
        "test entry should take the fast path"
    );
    let fast = project(entry);
    let reference = super::project_serde(entry.clone());
    assert_eq!(format!("{fast:?}"), format!("{reference:?}"));
    let owned = project_owned(entry.clone());
    assert_eq!(format!("{owned:?}"), format!("{reference:?}"));
}

#[test]
fn fast_projection_matches_serde_projection_for_user_and_assistant() {
    let user = serde_json::json!({
        "type": "user",
        "uuid": "u-1",
        "timestamp": "2026-01-01T00:00:00.000Z",
        "_codeagentRevision": 3,
        "isSidechain": false,
        "cwd": "D:\\work",
        "userType": "external",
        "version": "1.0.0",
        "isMeta": true,
        "isAutoWakeUp": false,
        "isCompactSummary": false,
        "isVisibleInTranscriptOnly": true,
        "entrypoint": "cli",
        "teamName": "team",
        "agentName": "agent",
        "promptId": "prompt",
        "gitBranch": "main",
        "slug": "slug",
        "agentId": "agent-id",
        "toolUseResult": {"ok": true},
        "isUserPrompt": true,
        "isMute": false,
        "extra": "x",
        "message": {
            "id": "m-1",
            "role": "user",
            "synthesized": false,
            "metadata": {"k": 1},
            "content": "hello"
        }
    });
    assert_fast_projection_matches_serde(&user);

    let assistant = serde_json::json!({
        "type": "assistant",
        "uuid": "u-2",
        "timestamp": "2026-01-01T00:00:01.000Z",
        "_codeagentRevision": 4,
        "isSidechain": false,
        "cwd": "D:\\work",
        "userType": "external",
        "version": "1.0.0",
        "message": {
            "id": "m-2",
            "type": "message",
            "role": "assistant",
            "providerId": "p",
            "modelId": "m",
            "metadata": {"a": 1},
            "usage": {
                "input_tokens": 1,
                "output_tokens": 2,
                "cache_creation_input_tokens": 3,
                "cache_read_input_tokens": 4
            },
            "isApiError": false,
            "stopReason": "end_turn",
            "modelResponseId": "r",
            "synthesized": true,
            "content": [
                {"type": "thinking", "thinking": "t"},
                {"type": "text", "text": "hi"},
                {"type": "tool_use", "id": "call", "name": "tool", "input": {"x": 1}}
            ]
        }
    });
    assert_fast_projection_matches_serde(&assistant);

    let tool_result = serde_json::json!({
        "type": "user",
        "uuid": "u-3",
        "timestamp": "2026-01-01T00:00:02.000Z",
        "_codeagentRevision": 5,
        "message": {
            "id": "m-3",
            "role": "user",
            "content": [
                {"type": "tool_result", "tool_use_id": "call", "content": "ok", "is_error": false}
            ]
        }
    });
    assert_fast_projection_matches_serde(&tool_result);

    // 形状不符合快速路径时回退到完整投影，结果仍与参考实现一致。
    for malformed in [
        serde_json::json!({"type": "user", "uuid": "u-4"}),
        serde_json::json!({"type": "user", "uuid": "u-4", "message": {"content": 1}}),
        serde_json::json!({"type": "assistant", "uuid": "u-5", "message": {}}),
    ] {
        assert!(super::fast::fast_project(&malformed).is_none());
        let fast = project(&malformed);
        let reference = super::project_serde(malformed.clone());
        assert_eq!(format!("{fast:?}"), format!("{reference:?}"));
    }
}
