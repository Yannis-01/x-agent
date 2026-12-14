//! 证据构造的集成测试入口：会话消息怎样渲染成证据文本，以及超长时怎样截断。

use codeagent_plugin_execution_plans::goal::evidence::{EVIDENCE_LIMIT, build};
use context_management_contracts::ToolCallId;
use context_management_contracts::session::{
    ConversationMessage, Message, MessageBlock, MessageHead, MessageId,
};

/// 证据渲染只关心「助手」与「非助手」两类角色，这里用最小的本地枚举表达。
#[derive(Clone, Copy)]
enum Role {
    System,
    User,
    Assistant,
    Tool,
}
use serde_json::{Value, json};

/// 截断后放在证据最前面的标记，带它后面那一个换行。
const OMITTED_MARKER: &str = "[earlier transcript omitted]\n";

#[test]
fn messages_are_rendered_in_the_documented_format() {
    let messages = vec![
        message(
            Role::User,
            vec![MessageBlock::Text {
                text: "请迁移".into(),
            }],
        ),
        message(
            Role::Assistant,
            vec![
                MessageBlock::Text {
                    text: "我来处理".into(),
                },
                MessageBlock::ToolUse {
                    id: tool_id("t1"),
                    name: "Read".into(),
                    input: json!({"path": "a.rs"}),
                },
            ],
        ),
        message(
            Role::Tool,
            vec![MessageBlock::ToolResult {
                tool_use_id: tool_id("t1"),
                content: json!("fn main() {}"),
                is_error: false,
            }],
        ),
        message(
            Role::Assistant,
            vec![MessageBlock::Thinking {
                thinking: "内部推理".into(),
            }],
        ),
    ];
    let text = build(&messages, None);
    assert!(text.contains("[user]\n请迁移"));
    assert!(text.contains("[assistant]\n我来处理"));
    assert!(text.contains("[tool_use:Read]\n{\"path\":\"a.rs\"}"));
    assert!(text.contains("[tool_result:t1]\nfn main() {}"));
    assert!(!text.contains("内部推理"));
}

#[test]
fn the_evidence_keeps_the_most_recent_24000_characters() {
    let long = "x".repeat(1_000);
    let messages: Vec<Message> = (0..40)
        .map(|i| {
            message(
                Role::User,
                vec![MessageBlock::Text {
                    text: format!("{i}{long}"),
                }],
            )
        })
        .collect();
    let text = build(&messages, None);
    assert!(text.starts_with("[earlier transcript omitted]"));
    assert!(text.len() < EVIDENCE_LIMIT + 200);
    assert!(text.contains("39xxxx"));
}

#[test]
fn messages_before_the_first_message_id_are_skipped() {
    let earlier = message_with_uuid("u1", "old turn");
    let current = message_with_uuid("u2", "this run");
    let text = build(&[earlier, current], Some("u2"));
    assert!(!text.contains("old turn"));
    assert!(text.contains("this run"));
}

// 以下是简报的测试没有覆盖、设计 7.4 节的表里有规定的情况。

#[test]
fn a_truncation_cuts_by_characters_not_bytes() {
    // 每条消息 1000 个汉字加一个序号，约占 3000 字节、1000 个字符。按字节截断只能留下约三分
    // 之一的内容，也就是八九条消息；按字符截断保留最近 24000 个字符，也就是二十三四条消息。
    let long = "长".repeat(1_000);
    let serial = |i: u32| format!("{i}{long}");
    let messages: Vec<Message> = (0..40)
        .map(|i| message(Role::User, vec![MessageBlock::Text { text: serial(i) }]))
        .collect();
    let text = build(&messages, None);
    assert!(text.starts_with(OMITTED_MARKER), "{text}");

    // 保留的部分从第一个空行之后开始，所以比 24000 个字符少，最多少一条消息。
    let tail = &text[OMITTED_MARKER.len()..];
    let longest_message = "[user]\n".chars().count() + serial(39).chars().count();
    let kept = tail.chars().count();
    assert!(kept <= EVIDENCE_LIMIT, "{kept}");
    assert!(
        kept > EVIDENCE_LIMIT - longest_message,
        "only {kept} characters were kept; a byte-based cut keeps about a third"
    );

    // 保留下来的是末尾的若干条完整的消息。数出第一款的序号，再看它之后的消息是否都在。
    assert!(tail.starts_with("[user]\n"), "{tail}");
    let first: u32 = tail["[user]\n".len()..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .expect("the kept part opens with a serial number");
    assert!(first <= 17, "only the messages from {first} on were kept");
    for i in first..40 {
        assert!(tail.contains(&serial(i)), "message {i} is missing");
    }
    assert!(
        !tail.contains(&serial(first - 1)),
        "message {} survived a cut inside it",
        first - 1
    );
}

#[test]
fn a_truncation_starts_after_the_first_blank_line_of_the_kept_part() {
    // 每条消息 17 个字符，加上分隔用的空行是 19 个。两条消息连同它们之间的空行多于 1 个字符，
    // 所以取末尾 24000 个字符时，起点落在一条消息的中间，而不是恰好落在消息的边界上。
    let serial = |i: u32| format!("{i:010}");
    let messages: Vec<Message> = (0..2000)
        .map(|i| message(Role::User, vec![MessageBlock::Text { text: serial(i) }]))
        .collect();
    let text = build(&messages, None);
    assert!(text.starts_with(OMITTED_MARKER));
    let tail = &text[OMITTED_MARKER.len()..];
    assert!(
        tail.starts_with("[user]\n"),
        "the kept part starts at a message boundary"
    );
    // 保留的部分由完整的消息组成，消息之间只有一个空行。
    let lines: Vec<&str> = tail.lines().collect();
    assert_eq!(
        lines[1].chars().count(),
        10,
        "the first kept message is whole"
    );
    assert_eq!(lines[lines.len() - 1], serial(1_999));
    for (index, line) in lines.iter().enumerate() {
        let position = index % 3;
        let expected = match position {
            0 => "[user]",
            2 => "",
            _ => continue,
        };
        assert_eq!(*line, expected, "line {index} of the kept part");
    }
}

#[test]
fn a_truncation_without_a_blank_line_keeps_the_whole_tail() {
    // 没有空行时无从按消息边界对齐，保留取到的全部 24000 个字符。
    let text = build(
        &[message(
            Role::User,
            vec![MessageBlock::Text {
                text: "y".repeat(30_000),
            }],
        )],
        None,
    );
    assert!(text.starts_with(OMITTED_MARKER));
    assert_eq!(
        text.chars().count(),
        EVIDENCE_LIMIT + OMITTED_MARKER.chars().count()
    );
    assert_eq!(text.matches('y').count(), EVIDENCE_LIMIT);
}

#[test]
fn an_evidence_at_or_below_the_limit_is_not_truncated() {
    // 连同标签一起恰好 24000 个字符：不截断，也不带说明。
    let label = "[user]\n";
    let body = "z".repeat(EVIDENCE_LIMIT - label.chars().count());
    let text = build(
        &[message(
            Role::User,
            vec![MessageBlock::Text { text: body.clone() }],
        )],
        None,
    );
    assert_eq!(text, format!("{label}{body}"));
    assert_eq!(text.chars().count(), EVIDENCE_LIMIT);
}

#[test]
fn an_evidence_one_character_over_the_limit_is_truncated() {
    let label = "[user]\n";
    let body = "z".repeat(EVIDENCE_LIMIT - label.chars().count() + 1);
    let text = build(
        &[message(Role::User, vec![MessageBlock::Text { text: body }])],
        None,
    );
    assert!(text.starts_with(OMITTED_MARKER), "{text}");
}

#[test]
fn blank_lines_inside_a_part_are_removed_and_parts_are_separated_by_one_blank_line() {
    let messages = vec![
        message(
            Role::User,
            vec![MessageBlock::Text {
                text: "\n\n  请迁移  \n\n".into(),
            }],
        ),
        message(Role::User, vec![MessageBlock::Text { text: "".into() }]),
        message(Role::User, vec![MessageBlock::Text { text: "   ".into() }]),
    ];
    assert_eq!(build(&messages, None), "[user]\n  请迁移  ");
}

#[test]
fn a_tool_result_keeps_its_blank_lines_out_of_the_evidence() {
    // 工具输出里的连续空行不能被当成两个部分之间的分隔：否则截断时会从这里切开，保留的部分
    // 就不再从一条消息的边界开始。
    let messages = vec![message(
        Role::Tool,
        vec![MessageBlock::ToolResult {
            tool_use_id: tool_id("t1"),
            content: json!("第一行\n\n\n第二行\n"),
            is_error: false,
        }],
    )];
    assert_eq!(build(&messages, None), "[tool_result:t1]\n第一行\n第二行");
}

#[test]
fn tool_input_stays_on_one_line_even_when_it_contains_a_string_with_a_blank_line() {
    // 入参的 JSON 写在一行里：字符串值里的换行被转义成 `\n` 两个字符，不会在证据里形成空行。
    let messages = vec![message(
        Role::Assistant,
        vec![MessageBlock::ToolUse {
            id: tool_id("t1"),
            name: "Write".into(),
            input: json!({"path": "a.md", "content": "标题\n\n正文"}),
        }],
    )];
    let text = build(&messages, None);
    assert_eq!(text.lines().count(), 2, "{text}");
    assert!(text.starts_with("[tool_use:Write]\n"), "{text}");
    // 键的顺序取决于 serde_json 的特性，所以把这一行解析回来再逐个键比较。
    let input = json_line(&text, 1);
    assert_eq!(input["path"], json!("a.md"));
    assert_eq!(input["content"], json!("标题\n\n正文"));
    assert_eq!(input.as_object().map(|object| object.len()), Some(2));
}

#[test]
fn parts_of_one_message_are_separate_parts() {
    let messages = vec![message(
        Role::Assistant,
        vec![
            MessageBlock::Text {
                text: "先看文件".into(),
            },
            MessageBlock::Text {
                text: "再看测试".into(),
            },
        ],
    )];
    assert_eq!(
        build(&messages, None),
        "[assistant]\n先看文件\n\n[assistant]\n再看测试"
    );
}

#[test]
fn system_and_tool_text_are_labelled_with_their_role() {
    let messages = vec![
        message(
            Role::System,
            vec![MessageBlock::Text {
                text: "系统说明".into(),
            }],
        ),
        message(
            Role::Tool,
            vec![MessageBlock::Text {
                text: "工具附言".into(),
            }],
        ),
    ];
    assert_eq!(
        build(&messages, None),
        "[system]\n系统说明\n\n[tool]\n工具附言"
    );
}

#[test]
fn tool_input_is_rendered_as_json_on_one_line() {
    let messages = vec![message(
        Role::Assistant,
        vec![MessageBlock::ToolUse {
            id: tool_id("t1"),
            name: "Bash".into(),
            input: json!({"command": "ls", "cwd": "a/b"}),
        }],
    )];
    let text = build(&messages, None);
    assert_eq!(text.lines().count(), 2, "{text}");
    assert!(text.starts_with("[tool_use:Bash]\n"), "{text}");
    // 键的顺序取决于 serde_json 的特性，所以把这一行解析回来再逐个键比较。
    let input = json_line(&text, 1);
    assert_eq!(input["command"], json!("ls"));
    assert_eq!(input["cwd"], json!("a/b"));
    assert_eq!(input.as_object().map(|object| object.len()), Some(2));
}

#[test]
fn tool_input_without_a_name_is_labelled_unknown() {
    let messages = vec![message(
        Role::Assistant,
        vec![MessageBlock::ToolUse {
            id: tool_id("t1"),
            name: String::new(),
            input: json!(null),
        }],
    )];
    assert!(build(&messages, None).starts_with("[tool_use:unknown]\n"));
}

#[test]
fn a_tool_result_is_rendered_by_the_shape_of_its_content() {
    let messages = vec![
        // 字符串：原样输出。
        message(
            Role::Tool,
            vec![MessageBlock::ToolResult {
                tool_use_id: tool_id("t1"),
                content: json!("fn main() {}"),
                is_error: false,
            }],
        ),
        // 数组：各部分按各自的类型输出，思考部分不包含。
        message(
            Role::Tool,
            vec![MessageBlock::ToolResult {
                tool_use_id: tool_id("t2"),
                content: json!([
                    {"type": "text", "text": "第一行"},
                    {"type": "thinking", "thinking": "不看"},
                    {"type": "image", "source": "…"},
                    {"type": "document"},
                    {"type": "screenshot"},
                    {}
                ]),
                is_error: true,
            }],
        ),
        // 其他 JSON 值：输出它的 JSON。
        message(
            Role::Tool,
            vec![MessageBlock::ToolResult {
                tool_use_id: tool_id("t3"),
                content: json!({"exit_code": 1}),
                is_error: true,
            }],
        ),
        // 空值：只有标签。
        message(
            Role::Tool,
            vec![MessageBlock::ToolResult {
                tool_use_id: tool_id("t4"),
                content: json!(null),
                is_error: false,
            }],
        ),
        // 没有调用标识。
        message(
            Role::Tool,
            vec![MessageBlock::ToolResult {
                tool_use_id: tool_id(""),
                content: json!("结果"),
                is_error: false,
            }],
        ),
    ];
    assert_eq!(
        build(&messages, None),
        concat!(
            "[tool_result:t1]\nfn main() {}\n\n",
            "[tool_result:t2]\n第一行\n[image omitted]\n[document omitted]\n[screenshot omitted]\n\n",
            "[tool_result:t3]\n{\"exit_code\":1}\n\n",
            "[tool_result:t4]\n\n",
            "[tool_result:unknown]\n结果",
        )
    );
}

#[test]
fn a_tool_result_whose_content_has_no_visible_part_is_only_a_label() {
    let messages = vec![message(
        Role::Tool,
        vec![MessageBlock::ToolResult {
            tool_use_id: tool_id("t1"),
            content: json!([{"type": "thinking", "thinking": "不看"}, {}]),
            is_error: false,
        }],
    )];
    assert_eq!(build(&messages, None), "[tool_result:t1]");
}

#[test]
fn a_tool_result_whose_content_is_only_whitespace_is_only_a_label() {
    // 只有空白或为空的输出没有可见内容，但这次调用确实返回过：保留标签。
    for content in [json!("  \n \n"), json!("")] {
        let messages = vec![message(
            Role::Tool,
            vec![MessageBlock::ToolResult {
                tool_use_id: tool_id("t1"),
                content,
                is_error: false,
            }],
        )];
        assert_eq!(build(&messages, None), "[tool_result:t1]");
    }
}

#[test]
fn media_and_other_blocks_are_replaced_by_markers() {
    let messages = vec![message(
        Role::User,
        vec![
            MessageBlock::Image {
                value: json!({"source": {"data": "…"}}),
            },
            MessageBlock::Document {
                value: json!({"title": "规范"}),
            },
        ],
    )];
    // 图片与文档各自是一个部分，只有一行说明，不带角色标签（设计 7.4 节的表）。
    // 附件与扩展现在是独立的消息类型，不再出现在内容块里，也不参与证据渲染。
    assert_eq!(
        build(&messages, None),
        "[image omitted]\n\n[document omitted]"
    );
}

#[test]
fn a_message_without_visible_content_contributes_nothing() {
    let messages = vec![
        message(
            Role::Assistant,
            vec![MessageBlock::Thinking {
                thinking: "内部推理".into(),
            }],
        ),
        message(Role::Assistant, vec![]),
        message(Role::System, vec![]),
    ];
    assert_eq!(build(&messages, None), "");
}

#[test]
fn a_first_message_id_that_matches_no_message_keeps_everything() {
    let messages = vec![
        message_with_uuid("u1", "first"),
        message_with_uuid("u2", "second"),
    ];
    assert_eq!(
        build(&messages, Some("missing")),
        "[user]\nfirst\n\n[user]\nsecond"
    );
}

#[test]
fn the_first_message_id_itself_is_part_of_the_evidence() {
    let messages = vec![
        message_with_uuid("u1", "old turn"),
        message_with_uuid("u2", "this run"),
    ];
    assert_eq!(
        build(&messages, Some("u1")),
        "[user]\nold turn\n\n[user]\nthis run"
    );
}

#[test]
fn an_empty_conversation_is_empty_evidence() {
    assert_eq!(build(&[], None), "");
}

/// 构造一个工具调用的标识。契约里的 `ToolCallId` 只能用元组构造。
fn tool_id(id: &str) -> ToolCallId {
    ToolCallId::new(id.to_owned())
}

/// 构造一条对话消息，标识与时间戳留空。
fn message(role: Role, blocks: Vec<MessageBlock>) -> Message {
    let body = ConversationMessage {
        head: MessageHead {
            id: MessageId(String::new()),
            uuid: String::new(),
            timestamp: String::new(),
            is_persist: true,
            is_mute: false,
            meta: Default::default(),
        },
        subtype: None,
        content: blocks,
        model_response_id: None,
        usage: None,
        synthesized: false,
        is_api_error: false,
        stop_reason: None,
    };
    match role {
        Role::System => Message::System(body),
        Role::User => Message::User(body),
        Role::Assistant => Message::Assistant(body),
        Role::Tool => Message::Tool(body),
    }
}

/// 构造一条带指定标识的用户消息，正文是一段文字。
fn message_with_uuid(uuid: &str, text: &str) -> Message {
    let mut message = message(
        Role::User,
        vec![MessageBlock::Text {
            text: text.to_owned(),
        }],
    );
    context_management_contracts::session::MessageExt::head_mut(&mut message).uuid =
        uuid.to_owned();
    message
}

/// 把证据里第 `index` 行的 JSON 解析回来。
///
/// 证据里 JSON 的键可能按字母顺序输出，也可能按插入顺序输出，取决于 serde_json 启用了哪些
/// 特性，而同一工作区里的其他 crate 会改变这一点。所以不把 JSON 当作文字整体比较，而是解析
/// 之后逐个键比较。这一行必须恰好是第 `index` 行：JSON 没有写在一行里时，测试在这里失败。
fn json_line(text: &str, index: usize) -> Value {
    let line = text
        .lines()
        .nth(index)
        .unwrap_or_else(|| panic!("the evidence has no line {index}: {text}"));
    serde_json::from_str(line)
        .unwrap_or_else(|error| panic!("line {index} is not JSON ({error}): {line}"))
}
