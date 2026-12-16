//! `projection` 的单元测试：档位策略、保护窗口、只读白名单、落盘引用与图片占位。

use super::*;
use context_management_contracts::ToolCallId;
use context_management_contracts::session::{ConversationMessageExt, MessageBlock, MessageId};
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_MESSAGE: AtomicU64 = AtomicU64::new(1_u64);

/// 给消息分配唯一标识与 uuid（生产里由转录赋值，测试里自己发号）。
fn with_identity(mut message: Message) -> Message {
    let sequence = NEXT_MESSAGE.fetch_add(1_u64, Ordering::SeqCst);
    let head = message.head_mut();
    head.id = MessageId(format!("message-{sequence}"));
    head.uuid = format!("uuid-{sequence}");
    message
}

/// 一条纯文本用户消息。
fn user_text(text: &str) -> Message {
    with_identity(Message::User(ConversationMessageExt::new(vec![
        MessageBlock::Text {
            text: text.to_owned(),
        },
    ])))
}

/// 一条助手工具调用消息。
fn tool_use(id: &str, name: &str, input: Value) -> Message {
    with_identity(Message::Assistant(ConversationMessageExt::new(vec![
        MessageBlock::ToolUse {
            id: ToolCallId::new(id.to_owned()),
            name: name.to_owned(),
            input,
        },
    ])))
}

/// 一条工具结果消息。
fn tool_result(id: &str, content: Value) -> Message {
    with_identity(Message::Tool(ConversationMessageExt::new(vec![
        MessageBlock::ToolResult {
            tool_use_id: ToolCallId::new(id.to_owned()),
            content,
            is_error: false,
        },
    ])))
}

/// 旧 Read 结果 + 其后 `turns` 个用户轮：结果落在软档保护窗口之外。
fn read_result_with_turns(len: usize, turns: usize) -> Vec<Message> {
    let mut messages = vec![
        user_text("old prompt"),
        tool_use("tool-1", "Read", json!({"file_path": "src/lib.rs"})),
        tool_result("tool-1", Value::String("a".repeat(len))),
    ];
    for index in 0_usize..turns {
        messages.push(user_text(&format!("later prompt {index}")));
    }
    messages
}

/// 命中裁剪的副本行（按视图顺序）。
fn pruned_rows(outcome: &ProjectionOutcome) -> Vec<&Message> {
    outcome
        .groups
        .iter()
        .flat_map(|group| group.rows.iter())
        .filter(|message| !message.head().is_persist)
        .collect()
}

fn soft_policy() -> StagePolicy {
    StagePolicy::of(HistoryPruneStage::Soft).expect("soft policy")
}

#[test]
fn prunes_a_long_read_result_into_head_and_tail() {
    let messages = read_result_with_turns(10_000_usize, 12_usize);
    let tools = index_tool_uses(&messages);
    let outcome = project_messages(&messages, HistoryPruneStage::Soft, &tools);
    let pruned = pruned_rows(&outcome);
    assert_eq!(pruned.len(), 1_usize);
    assert_eq!(outcome.soft_trimmed_results, 1_u32);
    assert!(outcome.estimated_tokens_freed > 0_u64);
    let pruned = pruned[0]
        .blocks()
        .iter()
        .find_map(|block| match block {
            MessageBlock::ToolResult { content, .. } => content.as_str().map(str::to_owned),
            _ => None,
        })
        .expect("pruned content");
    assert!(pruned.starts_with(&"a".repeat(SOFT_KEEP_HEAD_CHARS)));
    assert!(pruned.ends_with(&"a".repeat(SOFT_KEEP_TAIL_CHARS)));
    assert!(pruned.contains(TRIM_MARKER));
    // 副本非持久化、静默：不写转录、不发消息事件，并记录原条目 uuid 供编辑锚点还原。
    let copy = pruned_rows(&outcome)[0];
    assert!(!copy.head().is_persist);
    assert!(copy.head().is_mute);
    assert!(
        copy.head()
            .meta
            .get(context_management_contracts::ORIGINAL_UUID_META)
            .and_then(serde_json::Value::as_str)
            .is_some()
    );
}

#[test]
fn keeps_results_below_the_trigger_threshold() {
    let messages = read_result_with_turns(SOFT_TRIGGER_CHARS_PER_RESULT, 12_usize);
    let tools = index_tool_uses(&messages);
    let outcome = project_messages(&messages, HistoryPruneStage::Soft, &tools);
    assert!(!outcome.did_prune());
}

#[test]
fn hard_stage_keeps_only_the_head() {
    let messages = read_result_with_turns(10_000_usize, HARD_PROTECTED_USER_TURNS);
    let tools = index_tool_uses(&messages);
    let outcome = project_messages(&messages, HistoryPruneStage::Hard, &tools);
    let pruned_rows = pruned_rows(&outcome);
    assert_eq!(pruned_rows.len(), 1_usize);
    assert_eq!(outcome.hard_trimmed_results, 1_u32);
    let pruned = pruned_rows[0]
        .blocks()
        .iter()
        .find_map(|block| match block {
            MessageBlock::ToolResult { content, .. } => content.as_str().map(str::to_owned),
            _ => None,
        })
        .expect("pruned content");
    assert!(pruned.starts_with(&"a".repeat(HARD_KEEP_HEAD_CHARS)));
    assert!(!pruned.ends_with("a"));
}

#[test]
fn protects_recent_user_turns() {
    let messages = read_result_with_turns(10_000_usize, SOFT_PROTECTED_USER_TURNS - 1);
    let tools = index_tool_uses(&messages);
    assert!(
        !project_messages(&messages, HistoryPruneStage::Soft, &tools).did_prune(),
        "结果落在保护窗口内时不能裁"
    );
}

#[test]
fn keeps_write_tool_results() {
    let mut messages = read_result_with_turns(10_000_usize, 12_usize);
    messages[1] = tool_use("tool-1", "Write", json!({"file_path": "src/lib.rs"}));
    let tools = index_tool_uses(&messages);
    assert!(!project_messages(&messages, HistoryPruneStage::Soft, &tools).did_prune());
}

#[test]
fn skips_persisted_output_references() {
    let mut messages = read_result_with_turns(10_000_usize, 12_usize);
    messages[2] = tool_result(
        "tool-1",
        Value::String(format!("{PERSISTED_OUTPUT_PREFIX}\ncontent")),
    );
    let tools = index_tool_uses(&messages);
    assert!(!project_messages(&messages, HistoryPruneStage::Soft, &tools).did_prune());
}

#[test]
fn replaces_mcp_image_blocks_with_a_placeholder() {
    let mut messages = read_result_with_turns(10_usize, 12_usize);
    messages[1] = tool_use("tool-1", "mcp__browser__screenshot", json!({}));
    messages[2] = tool_result(
        "tool-1",
        json!([
            {"type": "text", "text": "截图如下"},
            {"type": "image", "source": {"type": "base64", "data": "a".repeat(8_000_usize)}},
            {"type": "resource", "resource": {"uri": "mcp://page/1"}},
        ]),
    );
    let tools = index_tool_uses(&messages);
    let outcome = project_messages(&messages, HistoryPruneStage::Soft, &tools);
    assert_eq!(outcome.groups.len(), 1_usize);
    assert_eq!(
        outcome.estimated_tokens_freed,
        8_000_u64 / IMAGE_BASE64_BYTES_PER_TOKEN
    );
    let blocks = pruned_rows(&outcome)[0]
        .blocks()
        .iter()
        .find_map(|block| match block {
            MessageBlock::ToolResult { content, .. } => content.as_array().cloned(),
            _ => None,
        })
        .expect("content array");
    // 只替换 image 项：同一结果里的文本与资源引用保持原样、顺序不变。
    assert_eq!(blocks.len(), 3_usize);
    assert_eq!(
        blocks[0].get("text").and_then(Value::as_str),
        Some("截图如下")
    );
    assert_eq!(
        blocks[1].get("text").and_then(Value::as_str),
        Some(IMAGE_PLACEHOLDER)
    );
    assert_eq!(
        blocks[2].get("type").and_then(Value::as_str),
        Some("resource")
    );
}

#[test]
fn is_idempotent_for_an_already_pruned_result() {
    let messages = read_result_with_turns(10_000_usize, 12_usize);
    let tools = index_tool_uses(&messages);
    let first = project_messages(&messages, HistoryPruneStage::Soft, &tools);
    let mut pruned_view = messages.clone();
    pruned_view[2] = first.groups[0].rows[0].clone();
    assert!(!project_messages(&pruned_view, HistoryPruneStage::Soft, &tools).did_prune());
    // 硬档同样幂等：头部 + 标记已经不再变短。
    let hard = project_messages(&pruned_view, HistoryPruneStage::Hard, &tools);
    assert!(hard.groups.is_empty() || hard.did_prune());
}

#[test]
fn prune_text_returns_none_when_nothing_shorter() {
    let policy = soft_policy();
    let short = "a".repeat(SOFT_TRIGGER_CHARS_PER_RESULT);
    assert!(prune_text(&short, &policy).is_none());
    assert!(prune_text("", &policy).is_none());
}

#[test]
fn classifies_read_only_commands() {
    assert!(is_read_only_bash_command("git log --oneline -5"));
    assert!(is_read_only_bash_command("cat src/lib.rs"));
    assert!(is_read_only_bash_command("cat a.txt | grep foo | head -5"));
    assert!(!is_read_only_bash_command("rm -rf target"));
    assert!(!is_read_only_bash_command("git push origin master"));
    assert!(!is_read_only_bash_command(""));
    // 任一段可写就整条不裁：链式命令、重定向、就地改写、写子命令。
    assert!(!is_read_only_bash_command("cat a.txt; rm b.txt"));
    assert!(!is_read_only_bash_command("echo hi > out.txt"));
    assert!(!is_read_only_bash_command("sed -i 's/a/b/' a.txt"));
    assert!(!is_read_only_bash_command("sort -o out.txt a.txt"));
    assert!(!is_read_only_bash_command("find . -delete"));
    assert!(!is_read_only_bash_command("date -s 2026-01-01"));
    assert!(!is_read_only_bash_command("git branch -D feature"));
    assert!(!is_read_only_bash_command(
        "git remote add upstream https://example.com/x.git"
    ));
    assert!(!is_read_only_bash_command("git diff --output=patch.diff"));
    assert!(is_read_only_tool("Read", &json!({})));
    assert!(is_read_only_tool("Bash", &json!({"command": "rg foo"})));
    assert!(!is_read_only_tool("Edit", &json!({})));
}

#[test]
fn groups_every_row_of_the_same_message() {
    // 一条模型回复的每个内容块在日志里各占一行、共用消息标识：替换时要把整条消息的所有行带上，
    // 否则未命中的行会被区间替换移出视图。
    let mut messages = read_result_with_turns(10_000_usize, 12_usize);
    let result_row = messages[2].clone();
    let mut sibling = result_row.clone();
    if let Some(conversation) = sibling.conversation_mut() {
        conversation.content = vec![MessageBlock::Text {
            text: "同一消息的另一行".to_owned(),
        }];
    }
    messages.insert(3_usize, sibling);
    let tools = index_tool_uses(&messages);
    let outcome = project_messages(&messages, HistoryPruneStage::Soft, &tools);
    assert_eq!(outcome.groups.len(), 1_usize);
    let group = &outcome.groups[0];
    assert_eq!(group.rows.len(), 2_usize, "同一条消息的两行都要带上");
    assert!(!group.rows[0].head().is_persist, "命中行是副本");
    assert!(group.rows[1].head().is_persist, "未命中的同行原样保留");
    assert_eq!(
        group.rows[1].head().uuid,
        group.rows[0].head().uuid,
        "两行共用消息标识"
    );
}

#[test]
fn indexes_tool_uses_by_id() {
    let messages = read_result_with_turns(10_usize, 1_usize);
    let tools = index_tool_uses(&messages);
    let info = tools
        .get(&ToolCallId::new("tool-1".to_owned()))
        .expect("indexed tool use");
    assert_eq!(info.name, "Read");
    assert_eq!(info.input, json!({"file_path": "src/lib.rs"}));
}
