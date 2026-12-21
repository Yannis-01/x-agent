//! 构造和读取转录条目的便捷方法：条目的磁盘判别、条目与消息内容的构造、用量换算、
//! 片段类型在接口协议里的取值。

use std::collections::BTreeMap;

use context_management_contracts::context::context_token_meter::NormalizedTokenUsage;
use context_management_contracts::session::{MessageBlock, MessageId, ParentType};
use context_management_contracts::transcript::transcript::{
    ChainEntryInput, EntryType, MessagePart, PartKind, ProviderEntryInput, ProviderMessage,
    SessionInitEntryInput, SystemEntryInput, TranscriptMessageInput, UsagePayload, UserContent,
    UserEntryInput, UserMessage,
};
use context_management_contracts::transcript::{
    EntryTypeExt, MessagePartExt, PartKindExt, ProviderEntryInputExt, SessionInitEntryInputExt,
    SystemEntryInputExt, SystemMessageExt, UsagePayloadExt, UserContentExt, UserEntryInputExt,
    UserMessageExt,
};
use serde_json::json;

fn chain() -> ChainEntryInput {
    ChainEntryInput {
        uuid: Some("u1".to_owned()),
        timestamp: "2026-12-09T00:00:00.000Z".to_owned(),
        is_sidechain: false,
        cwd: "/tmp".to_owned(),
        user_type: "external".to_owned(),
        version: "1".to_owned(),
    }
}

fn text(text: &str) -> MessageBlock {
    MessageBlock::Text {
        text: text.to_owned(),
    }
}

fn user_message(blocks: &[MessageBlock]) -> UserMessage {
    UserMessage::from_blocks(MessageId::default(), blocks, false)
}

#[test]
fn entry_type_from_disk_knows_new_tags() {
    // 工具结果并入 `type=user`：`tool` 不再是消息条目的磁盘类型。
    assert_eq!(EntryType::from_disk("tool", None), None);
    assert_eq!(
        EntryType::from_disk("user", None),
        Some(EntryType::TranscriptMessage)
    );
    assert_eq!(
        EntryType::from_disk("extension", None),
        Some(EntryType::TranscriptMessage)
    );
    assert_eq!(
        EntryType::from_disk("system", Some("init")),
        Some(EntryType::SessionInit)
    );
    assert_eq!(
        EntryType::from_disk("system", Some("compact_boundary")),
        Some(EntryType::CompactBoundary)
    );
    assert_eq!(
        EntryType::from_disk("system", Some("revert_boundary")),
        Some(EntryType::RevertBoundary)
    );
    // system 下没有专门列出的 subtype 是普通的 system 消息（例如 command、hook_result）。
    assert_eq!(
        EntryType::from_disk("system", Some("command")),
        Some(EntryType::TranscriptMessage)
    );
    assert_eq!(
        EntryType::from_disk("attachment", Some("metadata-change/cwd")),
        Some(EntryType::MetadataChanged)
    );
    assert_eq!(
        EntryType::from_disk("attachment", Some("metadata-change/")),
        Some(EntryType::TranscriptMessage)
    );
    // 旧 `system/metadata_changed` 形态不再兼容。
    assert_eq!(
        EntryType::from_disk("system", Some("metadata_changed")),
        None
    );
    assert_eq!(EntryType::from_disk("unknown-entry", None), None);
}

#[test]
fn disk_tags_round_trip_for_every_non_message_entry() {
    let others = [
        EntryType::Summary,
        EntryType::CustomTitle,
        EntryType::AiTitle,
        EntryType::LastPrompt,
        EntryType::FirstPrompt,
        EntryType::TaskSummary,
        EntryType::Tag,
        EntryType::AgentName,
        EntryType::AgentColor,
        EntryType::AgentSetting,
        EntryType::PrLink,
        EntryType::FileHistorySnapshot,
        EntryType::AttributionSnapshot,
        EntryType::QueueOperation,
        EntryType::InferenceMetrics,
        EntryType::Mode,
        EntryType::WorktreeState,
        EntryType::ContentReplacement,
        EntryType::ThreadGoal,
        EntryType::PendingGoalReplacement,
        EntryType::SessionMetadata,
        EntryType::SessionTokensAccumulated,
        EntryType::LegacyProgress,
        EntryType::RevertBoundary,
        EntryType::CompactBoundary,
        EntryType::Operation,
        EntryType::SessionInit,
    ];

    for kind in others {
        let (disk_type, subtype) = kind
            .disk_tag()
            .unwrap_or_else(|| panic!("{kind:?} has a disk tag"));
        assert_eq!(
            EntryType::from_disk(disk_type, subtype),
            Some(kind),
            "{kind:?}"
        );
    }
    assert_eq!(EntryType::TranscriptMessage.disk_tag(), None);
    assert_eq!(EntryType::MetadataChanged.disk_tag(), None);
}

#[test]
fn part_kind_names_match_the_serialized_part_types() {
    for kind in [
        PartKind::Text,
        PartKind::Subtask,
        PartKind::Reasoning,
        PartKind::File,
        PartKind::Tool,
        PartKind::StepStart,
        PartKind::StepFinish,
        PartKind::Snapshot,
        PartKind::Patch,
        PartKind::Agent,
        PartKind::Retry,
        PartKind::Compaction,
    ] {
        assert_eq!(json!(kind.as_str()), json!(kind), "{kind:?}");
    }
    assert_eq!(PartKind::StepStart.as_str(), "step-start");
    assert_eq!(PartKind::Compaction.as_str(), "compaction");
}

#[test]
fn content_blocks_map_to_the_protocol_parts() {
    let part = text("hi").to_part();

    assert!(matches!(&part, MessagePart::Text { text } if text == "hi"));
}

#[test]
fn user_content_writes_a_single_text_block_as_a_string() {
    assert!(matches!(
        UserContentExt::from_blocks(&[text("hi")]),
        UserContent::Text(text) if text == "hi"
    ));
    assert!(matches!(
        UserContentExt::from_blocks(&[text("a"), text("b")]),
        UserContent::Parts(parts) if parts.len() == 2
    ));
}

#[test]
fn entry_inputs_are_built_with_the_given_parts_and_default_flags() {
    let user = UserEntryInput::new(chain(), BTreeMap::new(), user_message(&[text("hi")]), true);
    assert_eq!(user.chain.cwd, "/tmp");
    assert_eq!(user.message.role, "user");
    assert!(user.is_user_prompt);
    assert!(user.flags.is_meta.is_none());

    let system = SystemEntryInput::new(chain(), BTreeMap::new(), None);
    assert!(system.message.is_none());
    assert!(system.flags.is_meta.is_none());

    let provider = ProviderEntryInput::new(
        chain(),
        BTreeMap::new(),
        ProviderMessage {
            provider_type: "steer".to_owned(),
            content: json!("继续"),
            part_kind: None,
            message_id: None,
        },
    );
    assert_eq!(provider.message.provider_type, "steer");
    assert_eq!(provider.message.content, json!("继续"));
    assert_eq!(
        provider.message.part_kind, None,
        "a fresh entry is not shown"
    );

    let init = SessionInitEntryInput::new(
        chain(),
        Some("default".to_owned()),
        None,
        Some("session-parent".to_owned()),
        Some(ParentType::Parent),
    );
    assert_eq!(init.permission_mode.as_deref(), Some("default"));
    assert_eq!(init.parent_session_id.as_deref(), Some("session-parent"));
    assert_eq!(init.parent_type, Some(ParentType::Parent));
}

#[test]
fn usage_round_trips_between_the_transcript_and_the_meter() {
    let usage = NormalizedTokenUsage {
        input_tokens: 10,
        output_tokens: 5,
        cache_creation_input_tokens: 3,
        cache_read_input_tokens: 7,
    };

    let payload = UsagePayload::from_usage(usage);

    assert_eq!(payload.input_tokens, 10);
    assert_eq!(payload.output_tokens, 5);
    assert_eq!(payload.cache_creation_input_tokens, 3);
    assert_eq!(payload.cache_read_input_tokens, 7);
    assert_eq!(UsagePayloadExt::into_usage(payload), usage);
}

#[test]
fn a_built_entry_serializes_as_the_same_json_as_a_literal_one() {
    let built = TranscriptMessageInput::Attachment(ProviderEntryInput::new(
        chain(),
        BTreeMap::new(),
        ProviderMessage {
            provider_type: "steer".to_owned(),
            content: json!("继续"),
            part_kind: None,
            message_id: None,
        },
    ));

    let value = serde_json::to_value(&built).unwrap();

    assert_eq!(value["type"], "attachment");
    assert_eq!(value["message"]["type"], "steer");
    assert_eq!(value["message"]["content"], "继续");
    assert_eq!(value["cwd"], "/tmp");
}
