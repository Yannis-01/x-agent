use super::*;
use crate::support;

/// 把写入形态摊平成盘上条目：与写入路径一致地序列化，并剥离顶层 null。
///
/// `message` 只用于保持「消息 → 条目」的调用形状，条目字段全部来自 `input`。
fn disk_entry(_message: &Message, input: &TranscriptMessageInput) -> EntryValue {
    let mut entry = serde_json::to_value(input).expect("message input serializes");
    let Some(fields) = entry.as_object_mut() else {
        panic!("message entry is an object");
    };
    fields.retain(|_, value| !value.is_null());
    fields
        .entry("uuid".to_owned())
        .or_insert_with(|| Value::String("generated".into()));
    entry
}

#[test]
fn message_round_trips_through_the_transcript_envelope() {
    let message = support::sample_message();
    let entry = disk_entry(&message, &message_entry(&message, Path::new("/w")));
    let Projected::Message(back) = project(&entry) else {
        panic!("must project")
    };
    assert_eq!(back.id, message.id);
    assert_eq!(back.uuid, message.uuid);
    assert_eq!(back.role, MessageRole::Assistant);
    assert_eq!(back.content.len(), 4);
    assert_eq!(back.usage, message.usage);
    assert_eq!(back.stop_reason.as_deref(), Some("end_turn"));
}

#[test]
fn compact_summary_message_is_marked_in_the_transcript_entry() {
    let message = Message {
        id: MessageId("compact-summary-op-1".into()),
        meta: std::collections::BTreeMap::from([(
            "isCompactSummary".into(),
            serde_json::Value::Bool(true),
        )]),
        ..support::sample_message()
    };
    let input = message_entry(&message, Path::new("/w"));
    assert_eq!(input.is_compact_summary, Some(true));
    let json = serde_json::to_value(input).unwrap();
    assert_eq!(json["isCompactSummary"], true);
}

#[test]
fn tool_role_is_stored_as_user_type_with_tool_role_in_the_envelope() {
    let tool = support::user_message("msg-9", "x");
    let tool = Message {
        role: MessageRole::Tool,
        content: vec![MessageBlock::ToolResult {
            tool_use_id: ToolUseId("t".into()),
            content: serde_json::json!({"ok":true}),
            is_error: true,
        }],
        ..tool
    };
    assert_eq!(disk_type(tool.role), MessageType::User);
    let entry = disk_entry(&tool, &message_entry(&tool, Path::new("/w")));
    let Projected::Message(back) = project(&entry) else {
        panic!("must project")
    };
    assert_eq!(back.role, MessageRole::Tool);
}

#[test]
fn init_entry_round_trips_and_is_not_a_message() {
    let entry = init_entry(
        &SessionId::from("s"),
        Path::new("/w"),
        PermissionMode::Auto,
        Some(&WorkspaceId::from("ws")),
        None,
        None,
        "2026-12-01T00:00:00.000Z",
    );
    let EntryInput::TranscriptMessage(input) = entry else {
        panic!("init is a transcript message")
    };
    let mut disk = disk_entry(&support::user_message("ignored", "x"), &input);
    disk["type"] = "system".into();
    let Projected::Init(info) = project(&disk) else {
        panic!("must be init")
    };
    assert_eq!(info.cwd, Path::new("/w"));
    assert_eq!(info.permission_mode, Some(PermissionMode::Auto));
    assert_eq!(info.workspace_id, Some(WorkspaceId::from("ws")));
    assert_eq!(
        info.parent_type, None,
        "旧数据没有 parentType 时按「未记录」处理"
    );
}

#[test]
fn foreign_entry_without_envelope_projects_role_and_content() {
    let entry = serde_json::json!({"type":"user","uuid":"u1","timestamp":"t","cwd":"/w","message":{"role":"user","content":[{"type":"text","text":"hi"}]}});
    let Projected::Message(message) = project(&entry) else {
        panic!("must project")
    };
    assert_eq!(message.role, MessageRole::User);
    assert!(matches!(&message.content[0], MessageBlock::Text(t) if t == "hi"));
    assert_eq!(message.id, MessageId(String::new()));
    assert_eq!(message.uuid, "u1");
}

#[test]
fn boundaries_and_metadata_entries_are_not_messages() {
    assert!(matches!(
        project(&serde_json::json!({"type":"system","subtype":"revert_boundary"})),
        Projected::Other
    ));
    assert!(matches!(
        project(&serde_json::json!({"type":"custom-title","customTitle":"x"})),
        Projected::Other
    ));
}

#[test]
fn render_message_pins_the_export_text_format() {
    let text = render_message(&support::sample_message());
    assert!(text.starts_with("## [2026-12-01T00:00:00.000Z] assistant (msg-1)\nhello\n"));
    assert!(text.contains("\n[thinking] plan\n"));
    assert!(text.contains("\n→ Bash {\"command\":\"ls\"}\n"));
    assert!(text.ends_with("\n← {\"ok\":true}\n"));
}

#[test]
fn placeholder_titles_degrade_in_the_fallback_chain() {
    assert!(is_placeholder_title("TUI session: foo"));
    assert!(is_placeholder_title("  "));
    assert!(!is_placeholder_title("Fix login"));
}

// 以下用例钉住 D12 信封的精确键名、各公开映射与 `project` 的每条规则分支：对称往返
// 测试发现不了编码端与解码端同时拼错的键名，不带 `message` 的元数据样例也绕过了
// `subtype` 与 `type` 两道门，因此这里直接断言落盘 JSON 与各分支的最小输入。

#[test]
fn envelope_pins_d12_keys_and_every_block_encoding() {
    let mut message = support::sample_message();
    message.content.extend([
        MessageBlock::Image(serde_json::json!({"source": "a"})),
        MessageBlock::Document(serde_json::json!({"title": "d"})),
        MessageBlock::Attachment(serde_json::json!({"name": "f"})),
        MessageBlock::Extension(serde_json::json!({"x": 1})),
    ]);
    message.model_response_id = Some("resp_1".into());
    message.synthesized = true;
    message.is_api_error = true;
    let entry = serde_json::to_value(message_entry(&message, Path::new("/w"))).unwrap();
    assert_eq!(entry["type"], "assistant");
    assert_eq!(entry["isMeta"], serde_json::Value::Null);
    assert_eq!(entry["uuid"], "11111111-1111-4111-8111-111111111111");
    assert_eq!(entry["timestamp"], "2026-12-01T00:00:00.000Z");
    assert_eq!(entry["isSidechain"], false);
    assert_eq!(entry["cwd"], "/w");
    assert_eq!(entry["userType"], "external");
    assert_eq!(entry["version"], APP_VERSION);
    assert_eq!(
        entry["message"],
        serde_json::json!({
            "role": "assistant",
            "content": [
                {"type": "text", "text": "hello"},
                {"type": "thinking", "thinking": "plan"},
                {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "ls"}},
                {"type": "tool_result", "tool_use_id": "toolu_1", "content": {"ok": true}, "is_error": false},
                {"type": "image", "value": {"source": "a"}},
                {"type": "document", "value": {"title": "d"}},
                {"type": "attachment", "value": {"name": "f"}},
                {"type": "extension", "value": {"x": 1}},
            ],
            "id": "msg-1",
            "modelResponseId": "resp_1",
            "usage": {"inputTokens": 1, "outputTokens": 2, "cacheCreationInputTokens": 3, "cacheReadInputTokens": 4},
            "synthesized": true,
            "isApiError": true,
            "stopReason": "end_turn",
        })
    );
}

#[test]
fn envelope_writes_null_for_absent_optional_fields() {
    let message = support::user_message("msg-2", "hi");
    let input = message_entry(&message, Path::new("/w"));
    let json = serde_json::to_value(&input).unwrap();
    assert_eq!(json["type"], "user");
    assert_eq!(
        json["message"],
        serde_json::json!({
            "role": "user",
            "content": [{"type": "text", "text": "hi"}],
            "id": "msg-2",
            "modelResponseId": null,
            "usage": null,
            "synthesized": false,
            "isApiError": false,
            "stopReason": null,
        })
    );
    let Projected::Message(back) = project(&disk_entry(&message, &input)) else {
        panic!("must project")
    };
    assert_eq!(
        (back.model_response_id, back.usage, back.stop_reason),
        (None, None, None)
    );
    assert!(!back.synthesized && !back.is_api_error);
}

#[test]
fn init_entry_pins_its_write_shape() {
    let EntryInput::TranscriptMessage(input) = init_entry(
        &SessionId::from("s"),
        Path::new("/w"),
        PermissionMode::Default,
        None,
        Some(&SessionId::from("p")),
        Some(ParentType::Parent),
        "2026-12-01T00:00:00.000Z",
    ) else {
        panic!("init is a transcript message")
    };
    let json = serde_json::to_value(&*input).unwrap();
    assert_eq!(json["uuid"], serde_json::Value::Null);
    assert_eq!(json["timestamp"], "2026-12-01T00:00:00.000Z");
    assert_eq!(json["isSidechain"], false);
    assert_eq!(json["cwd"], "/w");
    assert_eq!(json["userType"], "external");
    assert_eq!(json["version"], APP_VERSION);
    assert_eq!(json["type"], "system");
    assert_eq!(json["isMeta"], true);
    assert_eq!(
        json["message"],
        serde_json::json!({
            "role": "system",
            "subtype": "init",
            "sessionId": "s",
            "cwd": "/w",
            "permissionMode": "default",
            "workspaceId": null,
            "parentSessionId": "p",
            "parentType": "parent",
            "version": APP_VERSION,
        })
    );
}

#[test]
fn init_projection_restores_parent_version_and_permission_mode() {
    let entry = init_entry(
        &SessionId::from("s"),
        Path::new("/w"),
        PermissionMode::Plan,
        None,
        Some(&SessionId::from("p")),
        Some(ParentType::ForkRoot),
        "2026-12-01T00:00:00.000Z",
    );
    let EntryInput::TranscriptMessage(input) = entry else {
        panic!("init is a transcript message")
    };
    let mut disk = disk_entry(&support::user_message("ignored", "x"), &input);
    disk["type"] = "system".into();
    let Projected::Init(info) = project(&disk) else {
        panic!("must be init")
    };
    assert_eq!(info.cwd, Path::new("/w"));
    assert_eq!(info.permission_mode, Some(PermissionMode::Plan));
    assert_eq!(info.workspace_id, None);
    assert_eq!(info.parent_session_id, Some(SessionId::from("p")));
    assert_eq!(info.version, Some(APP_VERSION.to_owned()));
}

#[test]
fn role_names_round_trip_through_the_envelope() {
    let roles = [
        (MessageRole::System, "system", "system"),
        (MessageRole::User, "user", "user"),
        (MessageRole::Assistant, "assistant", "assistant"),
        (MessageRole::Tool, "tool", "user"),
    ];
    for (role, envelope_role, disk) in roles {
        let message = Message {
            role,
            ..support::user_message("r", "x")
        };
        let json = serde_json::to_value(message_entry(&message, Path::new("/w"))).unwrap();
        assert_eq!(json["message"]["role"], envelope_role);
        assert_eq!(json["type"], disk);
        let Projected::Message(back) = project(&disk_entry(
            &message,
            &message_entry(&message, Path::new("/w")),
        )) else {
            panic!("must project")
        };
        assert_eq!(back.role, role);
    }
}

#[test]
fn message_kind_round_trips_through_the_disk_subtype() {
    let kinds = [
        (MessageKind::Conversation, None),
        (MessageKind::HookResult, Some("hook_result")),
        (MessageKind::Command, Some("command")),
        (MessageKind::CompactBoundary, Some("compact_boundary")),
        (MessageKind::RevertBoundary, Some("revert_boundary")),
    ];
    for (kind, subtype) in kinds {
        let message = Message {
            kind,
            ..support::user_message("k", "x")
        };
        let input = message_entry(&message, Path::new("/w"));
        let json = serde_json::to_value(&input).unwrap();
        // 消息种类走条目顶层的 `subtype`；信封里不再出现 `kind` 字段。
        assert!(
            json["message"].get("kind").is_none(),
            "envelope must not carry `kind`: {json}"
        );
        assert_eq!(
            json.get("subtype").and_then(serde_json::Value::as_str),
            subtype,
            "{json}"
        );
        let Projected::Message(back) = project(&disk_entry(&message, &input)) else {
            panic!("must project")
        };
        assert_eq!(back.kind, kind);
    }
}

#[test]
fn attachment_kind_is_stored_as_a_top_level_payload_entry() {
    let payload = json!({"type": "date_change", "content": "2026-12-08"});
    let message = Message {
        kind: MessageKind::Attachment,
        content: vec![MessageBlock::Attachment(payload.clone())],
        ..support::user_message("msg-attach", "ignored")
    };
    let input = message_entry(&message, Path::new("/w"));
    let entry = serde_json::to_value(&input).unwrap();
    // 附件条目：磁盘判别是 `attachment`，载荷只在顶层 `attachment`，不写信封、不写 subtype。
    assert_eq!(entry["type"], "attachment");
    assert_eq!(entry["attachment"], payload);
    assert_eq!(entry["message"], Value::Null);
    assert_eq!(entry.get("subtype"), None);
    let Projected::Message(back) = project(&disk_entry(&message, &input)) else {
        panic!("attachment entry must project")
    };
    assert_eq!(back.kind, MessageKind::Attachment);
    assert_eq!(back.role, MessageRole::User);
    assert_eq!(back.uuid, message.uuid);
    assert_eq!(back.timestamp, message.timestamp);
    assert_eq!(back.content.len(), 1);
    assert!(matches!(&back.content[0], MessageBlock::Attachment(value) if value == &payload));
}

#[test]
fn foreign_attachment_entry_projects_as_a_user_side_attachment_message() {
    let entry = json!({
        "type": "attachment",
        "uuid": "a",
        "timestamp": "2026-12-08T00:00:00.000Z",
        "attachment": {"kind": "dir"},
    });
    let Projected::Message(message) = project(&entry) else {
        panic!("attachment entry must project")
    };
    assert_eq!(message.kind, MessageKind::Attachment);
    assert_eq!(message.role, MessageRole::User);
    assert_eq!(message.uuid, "a");
    assert_eq!(message.timestamp, "2026-12-08T00:00:00.000Z");
    // 没有信封就没有消息标识：恢复流程按视图序补 `msg-{n}`。
    assert_eq!(message.id, MessageId(String::new()));
    assert!(
        matches!(&message.content[..], [MessageBlock::Attachment(value)] if value == &json!({"kind": "dir"}))
    );
}

#[test]
fn attachment_entry_without_a_payload_is_not_a_message() {
    assert!(matches!(
        project(&json!({"type":"attachment","uuid":"a","timestamp":"t"})),
        Projected::Other
    ));
}

#[test]
fn attachment_kind_with_extra_blocks_keeps_the_envelope_shape() {
    // 顶层 `attachment` 只能装一个载荷：混入文本的附件消息退回信封形态，不丢内容。
    let message = Message {
        kind: MessageKind::Attachment,
        content: vec![
            MessageBlock::Text("see attached".into()),
            MessageBlock::Attachment(json!({"name": "f"})),
        ],
        ..support::user_message("msg-mixed", "ignored")
    };
    let input = message_entry(&message, Path::new("/w"));
    let entry = serde_json::to_value(&input).unwrap();
    assert_eq!(entry["type"], "user");
    assert_eq!(entry["subtype"], "attachment");
    assert_eq!(entry["attachment"], Value::Null);
    let Projected::Message(back) = project(&disk_entry(&message, &input)) else {
        panic!("envelope attachment must project")
    };
    assert_eq!(back.kind, MessageKind::Attachment);
    assert_eq!(back.content.len(), 2);
}

#[test]
fn permission_mode_names_round_trip_in_both_directions() {
    let pairs = [
        (PermissionMode::AcceptEdits, "acceptEdits"),
        (PermissionMode::BypassPermissions, "bypassPermissions"),
        (PermissionMode::Default, "default"),
        (PermissionMode::DontAsk, "dontAsk"),
        (PermissionMode::Plan, "plan"),
        (PermissionMode::Auto, "auto"),
    ];
    for (mode, name) in pairs {
        assert_eq!(permission_mode_name(mode), name);
        assert_eq!(parse_permission_mode(name), Some(mode));
    }
    assert_eq!(parse_permission_mode("Auto"), None);
}

#[test]
fn render_message_renders_errors_and_value_blocks() {
    let message = Message {
        timestamp: "t".into(),
        role: MessageRole::Tool,
        content: vec![
            MessageBlock::ToolResult {
                tool_use_id: ToolUseId("t".into()),
                content: serde_json::json!("boom"),
                is_error: true,
            },
            MessageBlock::Image(serde_json::json!(1)),
            MessageBlock::Document(serde_json::json!("d")),
            MessageBlock::Attachment(serde_json::json!({"a": 1})),
            MessageBlock::Extension(serde_json::json!([1, 2])),
        ],
        ..support::user_message("msg-2", "x")
    };
    assert_eq!(
        render_message(&message),
        "## [t] tool (msg-2)\n← \"boom\" (error)\n[image] 1\n[document] \"d\"\n[attachment] {\"a\":1}\n[extension] [1,2]\n"
    );
}

#[test]
fn every_placeholder_prefix_is_recognized() {
    assert_eq!(
        PLACEHOLDER_TITLE_PREFIXES,
        [
            "TUI session:",
            "TUI:",
            "opentui:",
            "New session",
            "untitled:"
        ]
    );
    for prefix in PLACEHOLDER_TITLE_PREFIXES {
        assert!(is_placeholder_title(&format!("\t{prefix} 7\n")), "{prefix}");
    }
    assert!(is_placeholder_title(""));
    assert!(!is_placeholder_title("untitled project"));
}

#[test]
fn project_preserves_unknown_or_malformed_blocks_whole_as_extension() {
    let entry = serde_json::json!({"type":"user","uuid":"u","timestamp":"t","message":{"role":"user","content":[
        {"type":"mystery","x":1},
        {"type":"text"},
        {"type":"image","source":{"type":"base64"}},
        {"type":"text","text":"ok","citations":[]}
    ]}});
    let Projected::Message(message) = project(&entry) else {
        panic!("must project")
    };
    assert_eq!(message.content.len(), 4);
    let preserved = [
        serde_json::json!({"type":"mystery","x":1}),
        serde_json::json!({"type":"text"}),
        serde_json::json!({"type":"image","source":{"type":"base64"}}),
    ];
    for (block, value) in message.content.iter().zip(preserved) {
        assert!(
            matches!(block, MessageBlock::Extension(v) if v == &value),
            "{block:?}"
        );
    }
    assert!(matches!(&message.content[3], MessageBlock::Text(text) if text == "ok"));
}

#[test]
fn project_projects_a_foreign_string_content_as_a_single_text_block() {
    let entry = serde_json::json!({"type":"user","uuid":"u1","timestamp":"t","cwd":"/w","message":{"role":"user","content":"hi"}});
    let Projected::Message(message) = project(&entry) else {
        panic!("must project")
    };
    assert_eq!(message.role, MessageRole::User);
    assert!(
        matches!(&message.content[..], [MessageBlock::Text(text)] if text == "hi"),
        "{:?}",
        message.content
    );
    let non_text = serde_json::json!({"type":"user","uuid":"u2","timestamp":"t","message":{"role":"user","content":null}});
    let Projected::Message(message) = project(&non_text) else {
        panic!("must project")
    };
    assert!(message.content.is_empty());
}

#[test]
fn project_returns_other_without_a_recognizable_message() {
    let unknown_role =
        serde_json::json!({"type":"user","message":{"role":"function","content":[]}});
    assert!(matches!(project(&unknown_role), Projected::Other));
}

#[test]
fn project_treats_null_subtype_as_absent_and_non_init_meta_as_message() {
    let entry = serde_json::json!({"type":"system","subtype":null,"is_meta":true,"message":{"role":"system","subtype":"local_command","content":[{"type":"text","text":"/clear"}]}});
    let Projected::Message(message) = project(&entry) else {
        panic!("null subtype is not a boundary")
    };
    assert_eq!(message.role, MessageRole::System);
    assert_eq!(message.kind, MessageKind::Conversation);
}

#[test]
fn project_reads_the_message_kind_from_the_disk_subtype() {
    // 本仓写入形态：边界条目同时带信封，视图里保留边界消息（id、时间戳等）。
    let own = serde_json::json!({"type":"system","subtype":"compact_boundary","uuid":"b","timestamp":"t","message":{"role":"system","content":[]}});
    let Projected::Message(message) = project(&own) else {
        panic!("a boundary written with an envelope stays a message")
    };
    assert_eq!(message.kind, MessageKind::CompactBoundary);
    // 外部写入的边界条目没有信封：不进入消息视图。
    let external = serde_json::json!({"type":"system","subtype":"compact_boundary","uuid":"b","timestamp":"t"});
    assert!(matches!(project(&external), Projected::Other));
    // 未识别的 subtype 不改变种类：默认仍是对话消息。
    let unknown = serde_json::json!({"type":"user","subtype":"weird","uuid":"u","timestamp":"t","message":{"role":"user","content":[]}});
    let Projected::Message(message) = project(&unknown) else {
        panic!("must project")
    };
    assert_eq!(message.kind, MessageKind::Conversation);
}

#[test]
fn project_ignores_non_message_types_even_when_they_carry_a_message() {
    let entry = serde_json::json!({"type":"custom-title","customTitle":"x","uuid":"c","timestamp":"t","message":{"role":"user","content":[{"type":"text","text":"hi"}]}});
    assert!(matches!(project(&entry), Projected::Other));
}

#[test]
fn init_projection_requires_is_meta_true() {
    let entry = init_entry(
        &SessionId::from("s"),
        Path::new("/w"),
        PermissionMode::Auto,
        None,
        None,
        None,
        "2026-12-01T00:00:00.000Z",
    );
    let EntryInput::TranscriptMessage(input) = entry else {
        panic!("init is a transcript message")
    };
    let mut disk = disk_entry(&support::user_message("ignored", "x"), &input);
    disk["type"] = "system".into();
    disk["isMeta"] = false.into();
    let Projected::Message(message) = project(&disk) else {
        panic!("without is_meta the init payload is an ordinary system message")
    };
    assert_eq!(message.role, MessageRole::System);
}
