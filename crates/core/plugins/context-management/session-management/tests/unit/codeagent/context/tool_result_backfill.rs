use super::*;

fn tool_use(id: &str) -> ContentBlock {
    ContentBlock::ToolUse {
        id: id.into(),
        name: "echo".into(),
        input: serde_json::json!({}),
        caller: None,
        cache_control: None,
    }
}

fn tool_result(id: &str, text: &str, is_error: bool) -> ContentBlock {
    ContentBlock::ToolResult {
        tool_use_id: id.into(),
        content: Some(MessageContent::Text(text.into())),
        is_error: Some(is_error),
        cache_control: None,
    }
}

fn text(text: &str) -> ContentBlock {
    ContentBlock::Text {
        text: text.into(),
        citations: None,
        cache_control: None,
    }
}

fn message(role: Role, blocks: Vec<ContentBlock>) -> AdapterMessage {
    AdapterMessage {
        role,
        content: MessageContent::Blocks(blocks),
    }
}

fn outline(messages: &[AdapterMessage]) -> Vec<String> {
    messages
        .iter()
        .map(|message| {
            let role = match message.role {
                Role::User => "user",
                Role::Assistant => "assistant",
                _ => "other",
            };
            let content = match &message.content {
                MessageContent::Text(text) => format!("text:{text}"),
                MessageContent::Blocks(blocks) => blocks
                    .iter()
                    .map(|block| match block {
                        ContentBlock::Text { text, .. } => format!("text:{text}"),
                        ContentBlock::ToolUse { id, .. } => format!("use:{id}"),
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content: Some(MessageContent::Text(text)),
                            is_error: Some(error),
                            ..
                        } => format!("result:{tool_use_id}:{text}:{error}"),
                        ContentBlock::ToolResult { tool_use_id, .. } => {
                            format!("result:{tool_use_id}")
                        }
                        _ => "other".into(),
                    })
                    .collect::<Vec<_>>()
                    .join(","),
            };
            format!("{role}:{content}")
        })
        .collect()
}

/// 缺少结果的调用：紧邻调用所在消息插入错误结果，后续消息不动。
#[test]
fn ut_backfills_missing_result_after_the_calling_message() {
    let mut messages = vec![
        message(Role::User, vec![text("first")]),
        message(Role::Assistant, vec![tool_use("call-0")]),
        message(Role::User, vec![text("next")]),
    ];

    let count = backfill_missing_tool_results(&mut messages);

    assert_eq!(count, 1);
    assert_eq!(
        outline(&messages),
        [
            "user:text:first",
            "assistant:use:call-0",
            "user:result:call-0:tool result lost:true",
            "user:text:next",
        ]
    );
}

/// 已有配对：原调用与原结果逐字保留，不追加。
#[test]
fn ut_keeps_paired_exchange_unchanged() {
    let mut messages = vec![
        message(Role::Assistant, vec![tool_use("call-0")]),
        message(Role::User, vec![tool_result("call-0", "ok", false)]),
    ];
    let before = outline(&messages);

    let count = backfill_missing_tool_results(&mut messages);

    assert_eq!(count, 0);
    assert_eq!(outline(&messages), before);
}

/// 结果在调用之后才配对：中间夹文本消息不打断配对。
#[test]
fn ut_result_after_a_text_message_still_pairs() {
    let mut messages = vec![
        message(Role::Assistant, vec![tool_use("call-0")]),
        message(Role::User, vec![text("progress")]),
        message(Role::User, vec![tool_result("call-0", "ok", false)]),
    ];
    let before = outline(&messages);

    assert_eq!(backfill_missing_tool_results(&mut messages), 0);
    assert_eq!(outline(&messages), before);
}

/// 同一消息多个未配对调用：一条用户消息里按调用顺序给出结果。
#[test]
fn ut_multiple_calls_produce_one_ordered_result_message() {
    let mut messages = vec![message(
        Role::Assistant,
        vec![tool_use("call-a"), tool_use("call-b")],
    )];

    let count = backfill_missing_tool_results(&mut messages);

    assert_eq!(count, 2);
    assert_eq!(
        outline(&messages),
        [
            "assistant:use:call-a,use:call-b",
            "user:result:call-a:tool result lost:true,result:call-b:tool result lost:true",
        ]
    );
}

/// 同一标识重复出现且没有结果：最多补一次。
#[test]
fn ut_duplicate_missing_id_is_synthesized_once() {
    let mut messages = vec![
        message(Role::Assistant, vec![tool_use("call-0")]),
        message(Role::Assistant, vec![tool_use("call-0")]),
    ];

    let count = backfill_missing_tool_results(&mut messages);

    assert_eq!(count, 1);
    let results = messages
        .iter()
        .flat_map(|message| match &message.content {
            MessageContent::Blocks(blocks) => blocks.clone(),
            MessageContent::Text(_) => Vec::new(),
        })
        .filter(|block| matches!(block, ContentBlock::ToolResult { tool_use_id, .. } if tool_use_id == "call-0"))
        .count();
    assert_eq!(results, 1);
}

/// 结果出现在调用之前不算配对：仍补缺失结果。
#[test]
fn ut_out_of_order_result_does_not_count() {
    let mut messages = vec![
        message(Role::User, vec![tool_result("call-0", "ok", false)]),
        message(Role::Assistant, vec![tool_use("call-0")]),
    ];

    assert_eq!(backfill_missing_tool_results(&mut messages), 1);
    assert_eq!(
        outline(&messages),
        [
            "user:result:call-0:ok:false",
            "assistant:use:call-0",
            "user:result:call-0:tool result lost:true",
        ]
    );
}

/// 没有工具调用时不改动消息。
#[test]
fn ut_messages_without_tool_calls_are_untouched() {
    let mut messages = vec![
        message(Role::User, vec![text("hello")]),
        message(Role::Assistant, vec![text("hi")]),
    ];
    let before = outline(&messages);

    assert_eq!(backfill_missing_tool_results(&mut messages), 0);
    assert_eq!(outline(&messages), before);
}

/// 在途调用从请求里移除；同一消息里另一个未配对调用保留，等待正常回填。
#[test]
fn ut_removal_drops_only_the_inflight_call() {
    let mut messages = vec![
        message(Role::Assistant, vec![tool_use("old")]),
        message(Role::Assistant, vec![tool_use("running")]),
    ];
    let inflight = ["running".to_owned()].into_iter().collect();

    assert_eq!(remove_inflight_tool_uses(&mut messages, &inflight), 1);
    assert_eq!(outline(&messages), ["assistant:use:old"]);
}

/// 移除后只剩思考块的 assistant 消息整条丢弃，避免发出空消息。
#[test]
fn ut_removal_drops_a_thinking_only_message() {
    let mut messages = vec![message(
        Role::Assistant,
        vec![
            ContentBlock::Thinking {
                thinking: "checking".into(),
                signature: None,
            },
            tool_use("running"),
        ],
    )];
    let inflight = ["running".to_owned()].into_iter().collect();

    assert_eq!(remove_inflight_tool_uses(&mut messages, &inflight), 1);
    assert!(messages.is_empty());
}

/// 移除后仍有正文的 assistant 消息保留正文。
#[test]
fn ut_removal_keeps_the_visible_text() {
    let mut messages = vec![message(
        Role::Assistant,
        vec![text("checking"), tool_use("running")],
    )];
    let inflight = ["running".to_owned()].into_iter().collect();

    assert_eq!(remove_inflight_tool_uses(&mut messages, &inflight), 1);
    assert_eq!(outline(&messages), ["assistant:text:checking"]);
}

/// 已经有结果的调用即使在集合里也不移除。
#[test]
fn ut_removal_ignores_a_paired_call() {
    let mut messages = vec![
        message(Role::Assistant, vec![tool_use("call-0")]),
        message(Role::User, vec![tool_result("call-0", "ok", false)]),
    ];
    let before = outline(&messages);
    let inflight = ["call-0".to_owned()].into_iter().collect();

    assert_eq!(remove_inflight_tool_uses(&mut messages, &inflight), 0);
    assert_eq!(outline(&messages), before);
}

/// 同一批次里已完成调用的结果保留，只移除仍在执行的那一个。
#[test]
fn ut_removal_keeps_completed_results_in_the_same_batch() {
    let mut messages = vec![
        message(Role::Assistant, vec![tool_use("done"), tool_use("running")]),
        message(Role::User, vec![tool_result("done", "ok", false)]),
    ];
    let inflight = ["running".to_owned()].into_iter().collect();

    assert_eq!(remove_inflight_tool_uses(&mut messages, &inflight), 1);
    assert_eq!(
        outline(&messages),
        ["assistant:use:done", "user:result:done:ok:false"]
    );
}
