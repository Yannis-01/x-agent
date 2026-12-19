//! `context-token-meter` 的计量契约：usage 锚点回溯、按模型选词表的估算链、构成分解。

use context_management_contracts::session::MessageExt;
use context_management_contracts::session::{
    AttachmentMessageExt, ConversationMessageExt, MessageHeadExt,
};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use codeagent_plugin_session_management::codeagent::context_token_meter::ContextTokenMeter;
use codeagent_plugin_session_management::codeagent::context_token_meter::estimation::estimate_token_count_local;
use context_management_contracts::context::{
    AnchorSource, AttachmentEstimator, CategoryOpts, ContextTokenMeterApi, CountTokensError,
    MeterError, NormalizedTokenUsage, TextEstimator, TokenCategory, TokenEstimate,
};
use context_management_contracts::session::{
    AttachmentMessage, BoundaryMessage, ConversationMessage, Message, MessageBlock, MessageHead,
    MessageId,
};
use context_management_contracts::{ToolCallId, ToolSchema};
use core_contracts::ModelRef;
use core_contracts::SessionId;

/// 测试用模型引用：计量只关心模型名，接入方固定为 `test`。
fn model_ref(model_id: &str) -> ModelRef {
    ModelRef {
        provider_id: Some("test".into()),
        model_id: model_id.to_owned(),
    }
}

/// 只走采样加权粗估（本地词表不可用）的实例：用于钉住兜底链口径。
fn fallback_meter() -> ContextTokenMeter {
    ContextTokenMeter::without_tokenizer()
}

/// 生产口径：带本地 BPE 词表的实例。
fn bpe_meter() -> ContextTokenMeter {
    ContextTokenMeter::new()
}

fn glm() -> ModelRef {
    model_ref("glm-4-9b-chat")
}

fn gpt4o() -> ModelRef {
    model_ref("gpt-4o")
}

fn unknown_model() -> ModelRef {
    model_ref("claude-sonnet")
}

fn session() -> SessionId {
    SessionId::from("session")
}

fn empty_tools() -> Vec<ToolSchema> {
    Vec::new()
}

/// 测试消息的消息头：`id` 同时作为消息 ID 与 `uuid`，`timestamp` 留空；消息会写入转录、
/// 让上层感知。
fn head(id: &str) -> MessageHead {
    MessageHead {
        id: MessageId(id.into()),
        uuid: id.into(),
        is_persist: true,
        ..MessageHead::new()
    }
}

/// 会话消息体：本文件的会话消息都是 system / user / assistant / tool 消息，一定取得到。
fn body(message: &mut Message) -> &mut ConversationMessage {
    message.conversation_mut().expect("conversation message")
}

/// 指定内容块的会话消息；`wrap` 是 `Message` 的变体构造函数（如 `Message::User`）。
fn conversation_message(
    id: &str,
    wrap: fn(ConversationMessage) -> Message,
    content: Vec<MessageBlock>,
) -> Message {
    let mut message = ConversationMessage::new(content);
    message.head = head(id);
    wrap(message)
}

/// 带给定用量与标记的助手消息，没有内容块。
fn assistant_message(
    id: &str,
    usage: NormalizedTokenUsage,
    synthesized: bool,
    is_api_error: bool,
) -> Message {
    let mut message = ConversationMessage::new(Vec::new());
    message.head = head(id);
    message.usage = Some(usage);
    message.synthesized = synthesized;
    message.is_api_error = is_api_error;
    Message::Assistant(message)
}

/// 只含给定内容块的会话消息。
fn block_message(
    id: &str,
    wrap: fn(ConversationMessage) -> Message,
    blocks: Vec<MessageBlock>,
) -> Message {
    conversation_message(id, wrap, blocks)
}

fn text_message(id: &str, wrap: fn(ConversationMessage) -> Message, text: &str) -> Message {
    conversation_message(
        id,
        wrap,
        vec![MessageBlock::Text {
            text: text.to_owned(),
        }],
    )
}

/// 附件消息：只带提供方类型与元数据，没有内容块。
fn attachment_message(id: &str, subtype: &str, content: serde_json::Value) -> Message {
    Message::Attachment(AttachmentMessage {
        head: head(id),
        subtype: subtype.to_owned(),
        content,
        part_kind: None,
    })
}

/// 空的压缩边界：回溯到它即停止。
fn compact_boundary(id: &str) -> Message {
    Message::CompactBoundary(BoundaryMessage { head: head(id) })
}

fn usage(input: u64, output: u64) -> NormalizedTokenUsage {
    NormalizedTokenUsage {
        input_tokens: input,
        output_tokens: output,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
    }
}

// —— usage 锚点读取 ——

#[test]
fn last_api_usage_skips_unfinished_and_synthetic_messages() {
    let sample = NormalizedTokenUsage {
        input_tokens: 20,
        output_tokens: 8,
        cache_creation_input_tokens: 5,
        cache_read_input_tokens: 10,
    };
    let messages = [
        assistant_message("completed", sample, false, false),
        assistant_message("unfinished", NormalizedTokenUsage::default(), false, false),
        assistant_message("synthetic", sample, true, false),
        assistant_message("error", sample, false, true),
    ];

    assert_eq!(
        fallback_meter().get_last_api_usage(&session(), &messages),
        Ok(Some(sample))
    );
    assert_eq!(
        fallback_meter().get_last_api_usage(&session(), &messages[1..]),
        Ok(None)
    );
}

#[test]
fn last_api_usage_stops_at_compact_boundary() {
    let sample = usage(20, 8);
    // 只有压缩边界之前的助手消息带有效用量：不得越过边界返回旧用量。
    let messages = [
        assistant_message("before", sample, false, false),
        compact_boundary("boundary"),
    ];
    assert_eq!(
        fallback_meter().get_last_api_usage(&session(), &messages),
        Ok(None)
    );

    // 边界之后出现新的有效用量时正常返回。
    let messages = [
        assistant_message("before", sample, false, false),
        compact_boundary("boundary"),
        assistant_message("after", sample, false, false),
    ];
    assert_eq!(
        fallback_meter().get_last_api_usage(&session(), &messages),
        Ok(Some(sample))
    );
}

// —— 本地粗估：采样 + 字符分类加权（弃用 len/4） ——

#[test]
fn local_estimation_weights_character_classes() {
    // 空内容不参与折算。
    assert_eq!(estimate_token_count_local("", None), 0);
    // 短内容同样走分类加权：ASCII 字母数字 0.25 token/字符。
    assert_eq!(estimate_token_count_local(&"a".repeat(100), None), 25);
    assert_eq!(estimate_token_count_local(&"a".repeat(400), None), 100);
    // 固定文件类型比率已废弃：json 扩展名不再把 400 字符折半。
    assert_eq!(
        estimate_token_count_local(&"x".repeat(100), Some("json")),
        25
    );
    // CJK 1 token/字符，不会被 4 字符/token 低估。
    assert_eq!(estimate_token_count_local(&"中".repeat(400), None), 400);
    // JSON 结构字符按标点计权，密集 JSON 自然得到更高质量。
    assert_eq!(estimate_token_count_local(r#"{"a":1}"#, None), 6);
    // 空白 0.125 token/字符。
    assert_eq!(estimate_token_count_local(&" ".repeat(800), None), 100);
}

#[test]
fn local_estimation_samples_long_text() {
    // 长文本按步长跨步取样，分类结论与短文本一致（±1%）。
    let ascii = estimate_token_count_local(&"a".repeat(1_024_000), None);
    assert!(
        (255_000..=257_000).contains(&ascii),
        "ascii={ascii} 应≈256000"
    );
    let cjk = estimate_token_count_local(&"中".repeat(1_024_000), None);
    assert!(
        (1_022_000..=1_026_000).contains(&cjk),
        "cjk={cjk} 应≈1024000"
    );
    let spaces = estimate_token_count_local(&" ".repeat(1_024_000), None);
    assert!(
        (127_000..=129_000).contains(&spaces),
        "spaces={spaces} 应≈128000"
    );
}

// —— 本地 BPE 词表链：按模型族选词表 ——

#[test]
fn embedded_glm_vocabulary_loads_and_counts() {
    let meter = bpe_meter();
    let tokenizer = meter.local_tokenizer().expect("生产口径应挂载本地词表");

    // 基准值由上游 tiktoken（同一词表 + 同一预分词正则）交叉验证：
    // 见 assets/tokenizers/README.md 的更新说明，换词表时必须同步这些断言。
    assert_eq!(meter.estimate_text("hello world", &glm()).unwrap(), 2);
    assert_eq!(
        meter
            .estimate_text(r#"{"file_path":"a.txt"}"#, &glm())
            .unwrap(),
        7
    );
    assert_eq!(
        meter
            .estimate_text(
                "把 token 估算做准，需要同时考虑 CJK、空 白 and JSON { } [ ] : ,",
                &glm()
            )
            .unwrap(),
        23
    );
    // 空文本恒为 0，且不触发构建失败。
    assert_eq!(meter.estimate_text("", &glm()).unwrap(), 0);

    // 词表完整性与幂等：同一实例重复计数结果一致。
    assert_eq!(tokenizer.vocabulary_len(&glm()), Some(151_329));
    assert!(tokenizer.is_loaded(&glm()));
    assert_eq!(
        meter.estimate_text("hello world", &glm()).unwrap(),
        meter.estimate_text("hello world", &glm()).unwrap()
    );
}

#[test]
fn model_family_selects_the_matching_vocabulary() {
    let meter = bpe_meter();
    let tokenizer = meter.local_tokenizer().expect("生产口径应挂载本地词表");
    let text = "你好世界".repeat(10);

    // 惰性构建：没有计数请求前不加载词表。
    assert!(!tokenizer.is_loaded(&glm()));
    assert!(!tokenizer.is_loaded(&gpt4o()));

    // GLM 族用内嵌词表；OpenAI 族用 tiktoken-rs 内置词表（o200k）。
    let glm_count = meter.estimate_text(&text, &glm()).unwrap();
    let openai_count = meter.estimate_text(&text, &gpt4o()).unwrap();
    assert!(tokenizer.is_loaded(&glm()));
    assert!(tokenizer.is_loaded(&gpt4o()));
    // 两套词表对同一段中文的覆盖率接近，但都远低于粗估的 40（1 token/字符）。
    assert!(glm_count < 40, "glm={glm_count}");
    assert!(openai_count < 40, "openai={openai_count}");
    // 词表来源可区分：内嵌 GLM 词表能报出条目数，内置 OpenAI 词表不统计条目数。
    assert_eq!(tokenizer.vocabulary_len(&glm()), Some(151_329));
    assert_eq!(tokenizer.vocabulary_len(&gpt4o()), None);

    // 没有公开词表的模型族（Claude / Gemini / 自建）直接回退采样加权：40 个汉字 = 40。
    assert!(!tokenizer.is_loaded(&unknown_model()));
    assert_eq!(meter.estimate_text(&text, &unknown_model()).unwrap(), 40);
    assert!(tokenizer.vocabulary_len(&unknown_model()).is_none());
}

#[test]
fn cjk_text_is_not_underestimated_by_the_character_ratio() {
    let precise = bpe_meter();
    let fallback = fallback_meter();
    let text = "你好世界".repeat(10);

    // 兜底链按 1 token/字符计权，不会出现 4 字符/token 的严重低估。
    assert_eq!(fallback.estimate_text(&text, &glm()).unwrap(), 40);
    // GLM4 词表对中文常见词合并很强：40 个汉字只有 20 个 token（官方值）。
    // 兜底链在此是高估方向——阈值判定宁可高估，不会因低估而压缩过晚。
    assert_eq!(precise.estimate_text(&text, &glm()).unwrap(), 20);
}

#[test]
fn repeated_ascii_text_is_merged_by_bpe() {
    let precise = bpe_meter();
    let fallback = fallback_meter();
    let text = "a".repeat(400);
    // 重复字符被 BPE 合并：400 个 'a' 只有 50 个 token（官方值），粗估给 100。
    assert_eq!(precise.estimate_text(&text, &glm()).unwrap(), 50);
    assert_eq!(fallback.estimate_text(&text, &glm()).unwrap(), 100);
}

#[test]
fn messages_and_tools_use_the_same_estimation_chain() {
    let meter = fallback_meter();
    assert_eq!(meter.estimate_text(&"a".repeat(400), &glm()).unwrap(), 100);

    let mut message = assistant_message("m", NormalizedTokenUsage::default(), false, false);
    body(&mut message).content = vec![MessageBlock::Text {
        text: "b".repeat(400),
    }];
    assert_eq!(meter.estimate_messages(&[message], &glm()).unwrap(), 100);

    // 空工具清单不产生 token。
    assert_eq!(meter.estimate_tools(&empty_tools(), &glm()).unwrap(), 0);
    let tools = vec![ToolSchema {
        name: "Read".into(),
        description: Some("read".into()),
        input_schema: serde_json::json!({}),
        cache_control: None,
        allowed_callers: None,
        defer_loading: None,
        eager_input_streaming: None,
        strict: None,
    }];
    assert!(meter.estimate_tools(&tools, &glm()).unwrap() > 0);
}

#[test]
fn message_estimation_dispatches_by_block() {
    let meter = fallback_meter();
    let mut message = assistant_message("m", NormalizedTokenUsage::default(), false, false);
    body(&mut message).content = vec![
        MessageBlock::Thinking {
            thinking: "t".repeat(400),
        },
        MessageBlock::ToolUse {
            id: ToolCallId::new("tool-1"),
            name: "Read".into(),
            input: serde_json::json!({"file_path": "a.txt"}),
        },
        MessageBlock::ToolResult {
            tool_use_id: ToolCallId::new("tool-1"),
            content: serde_json::json!("r".repeat(400)),
            is_error: false,
        },
        // 不透明媒体走保守常量，禁止按 base64 长度估算。
        MessageBlock::Image {
            value: serde_json::json!("base64-payload"),
        },
        MessageBlock::Document {
            value: serde_json::json!({"type": "pdf"}),
        },
    ];
    let tokens = meter.estimate_messages(&[message], &glm()).unwrap();
    // 100 (thinking) + tool_use + 100 (tool_result) + 2000 + 2000。
    assert!(tokens >= 4_203, "tokens={tokens}");
    assert!(tokens <= 4_260, "tokens={tokens}");
}

#[test]
fn attachment_estimates_use_builtin_rules() {
    let meter = fallback_meter();
    let image = AttachmentMessage::new("image", serde_json::json!(7_u32));
    assert_eq!(
        meter.estimate_attachment(&image, &glm()).unwrap().tokens,
        2_000
    );

    let text = AttachmentMessage::new("file", serde_json::json!("x".repeat(400)));
    assert_eq!(
        meter.estimate_attachment(&text, &glm()).unwrap().tokens,
        100
    );
}

struct FixedEstimator {
    calls: Arc<AtomicUsize>,
    tokens: u64,
}

impl AttachmentEstimator for FixedEstimator {
    fn estimate(
        &self,
        _attachment: &AttachmentMessage,
        _text_estimator: &TextEstimator<'_>,
    ) -> Result<TokenEstimate, MeterError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Ok(TokenEstimate {
            tokens: self.tokens,
            estimator_id: "test.fixed".into(),
        })
    }
}

#[test]
fn registered_estimators_win_over_the_common_chain() {
    let meter = fallback_meter();
    let calls = Arc::new(AtomicUsize::new(0));
    meter
        .register_attachment_estimate(
            "file",
            Box::new(FixedEstimator {
                calls: Arc::clone(&calls),
                tokens: 777,
            }),
        )
        .unwrap();

    let attachment = AttachmentMessage::new("file", serde_json::json!("x".repeat(400)));
    assert_eq!(
        meter
            .estimate_attachment(&attachment, &glm())
            .unwrap()
            .tokens,
        777
    );

    // 消息级估算同样按附件的提供方类型分发。
    let message = attachment_message("a", "file", serde_json::json!("x".repeat(400)));
    assert_eq!(meter.estimate_messages(&[message], &glm()).unwrap(), 777);
    assert_eq!(calls.load(Ordering::Relaxed), 2);

    // 未注册类型走 common 通用粗估链，注册是增强不是替换。
    let other = attachment_message("b", "diagnostics", serde_json::json!("x".repeat(400)));
    assert!(meter.estimate_messages(&[other], &glm()).unwrap() > 0);
    assert_eq!(calls.load(Ordering::Relaxed), 2);
}

#[test]
fn attachment_registration_rejects_duplicates() {
    let meter = fallback_meter();
    let estimator = || {
        Box::new(FixedEstimator {
            calls: Arc::new(AtomicUsize::new(0)),
            tokens: 1,
        }) as Box<dyn AttachmentEstimator>
    };
    assert_eq!(
        meter.register_attachment_estimate("file", estimator()),
        Ok(())
    );
    assert_eq!(
        meter.register_attachment_estimate("file", estimator()),
        Err(MeterError::AlreadyRegistered)
    );
}

// —— get_token：锚点 + 追加估算 ——

#[test]
fn get_token_uses_the_usage_anchor_and_appends_estimates() {
    let sample = NormalizedTokenUsage {
        input_tokens: 100,
        output_tokens: 50,
        cache_creation_input_tokens: 10,
        cache_read_input_tokens: 20,
    };
    let anchor = assistant_message("anchor", sample, false, false);
    let appended = text_message("appended", Message::User, &"x".repeat(400));
    let messages = [anchor, appended];
    let tools = empty_tools();
    let session = session();

    // base = 100 + 10 + 20 + 50 = 180；锚点后 400 字符 ≈ 100 token。
    assert_eq!(
        fallback_meter()
            .get_token(&session, &messages, &tools, &glm(), false)
            .unwrap(),
        280
    );
    // input_only 不含 output：base = 100 + 10 + 20 = 130，总计 230。
    assert_eq!(
        fallback_meter()
            .get_token(&session, &messages, &tools, &glm(), true)
            .unwrap(),
        230
    );
}

#[test]
fn get_token_backtracks_parallel_tool_call_splits() {
    let mut earliest = assistant_message("split-1", usage(1_000, 100), false, false);
    body(&mut earliest).model_response_id = Some("resp-1".into());
    let mut later = assistant_message("split-2", usage(10, 5), false, false);
    body(&mut later).model_response_id = Some("resp-1".into());
    // 交错的 tool_result 没有响应 ID：回溯必须跨越它继续，并计入追加估算。
    let tool_result = block_message(
        "tool-result",
        Message::Tool,
        vec![MessageBlock::ToolResult {
            tool_use_id: ToolCallId::new("tool-1"),
            content: serde_json::json!(""),
            is_error: false,
        }],
    );
    let appended = text_message("appended", Message::User, &"x".repeat(400));
    let messages = [earliest, tool_result, later, appended];

    // 锚点前移到同响应的首个拆分记录：base = 1000 + 100，追加 400 字符 ≈ 100 token。
    assert_eq!(
        fallback_meter()
            .get_token(&session(), &messages, &empty_tools(), &glm(), false)
            .unwrap(),
        1_200
    );
}

#[test]
fn get_token_stops_backtracking_at_a_different_response() {
    let mut previous = assistant_message("previous", usage(400, 0), false, false);
    body(&mut previous).model_response_id = Some("resp-1".into());
    let mut anchor = assistant_message("anchor", usage(50, 0), false, false);
    body(&mut anchor).model_response_id = Some("resp-2".into());
    let appended = text_message("appended", Message::User, &"x".repeat(400));
    let messages = [previous, anchor, appended];

    // 不同响应的助手消息不是兄弟记录：只用锚点自身用量，不回溯到上一轮的 400。
    assert_eq!(
        fallback_meter()
            .get_token(&session(), &messages, &empty_tools(), &glm(), false)
            .unwrap(),
        150
    );
}

#[test]
fn get_token_falls_back_to_the_whole_history_without_usage() {
    let messages = [text_message("m", Message::User, &"x".repeat(400))];
    let tools = empty_tools();
    assert_eq!(
        fallback_meter()
            .get_token(&session(), &messages, &tools, &glm(), false)
            .unwrap(),
        100
    );

    // 无锚点时兜底链必须补上工具定义：粗估消息会漏掉工具 schema。
    let tools = vec![ToolSchema {
        name: "Read".into(),
        description: Some("read".into()),
        input_schema: serde_json::json!({"type": "object"}),
        cache_control: None,
        allowed_callers: None,
        defer_loading: None,
        eager_input_streaming: None,
        strict: None,
    }];
    let tokens = fallback_meter()
        .get_token(&session(), &messages, &tools, &glm(), false)
        .unwrap();
    assert!(tokens > 100, "tokens={tokens}");
}

#[test]
fn get_token_stops_at_a_compact_boundary_and_estimates_everything() {
    let mut before = assistant_message("before", usage(9_000, 0), false, false);
    body(&mut before).content = vec![MessageBlock::Text {
        text: "y".repeat(4_000),
    }];
    let boundary = compact_boundary("boundary");
    let after = text_message("after", Message::User, &"x".repeat(400));
    let messages = [before, boundary, after];

    // 边界之前的用量不再作锚点；但“全量估算”覆盖整个消息数组（AR-EST-A03），
    // 不砍边界前消息，避免压缩后低估。
    let tokens = fallback_meter()
        .get_token(&session(), &messages, &empty_tools(), &glm(), false)
        .unwrap();
    assert_eq!(tokens, 1_100);
}

/// 给消息头设置 RFC 3339 时间戳，用于区分替换前后的旧锚点与新锚点。
fn with_timestamp(mut message: Message, timestamp: &str) -> Message {
    message.head_mut().timestamp = timestamp.to_owned();
    message
}

/// 在合成摘要消息的 meta 里写入 usage 锚点记录。
fn summary_with_usage(
    id: &str,
    timestamp: &str,
    anchor_input: u64,
    delta: Option<i64>,
    anchor_only: bool,
) -> Message {
    let mut message = with_timestamp(text_message(id, Message::User, &"s".repeat(400)), timestamp);
    let meta = &mut message.head_mut().meta;
    meta.insert(
        "usageAnchor".to_owned(),
        serde_json::json!({
            "input_tokens": anchor_input,
            "output_tokens": 0,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 0,
        }),
    );
    if let Some(delta) = delta {
        meta.insert("usageDelta".to_owned(), serde_json::json!(delta));
        meta.insert("usageDeltaUntil".to_owned(), serde_json::json!(timestamp));
    }
    if anchor_only {
        meta.insert("usageAnchorOnly".to_owned(), serde_json::json!(true));
    }
    message
}

#[test]
fn compact_summary_usage_anchor_is_read_as_last_usage_and_token_base() {
    let boundary = compact_boundary("boundary");
    let summary = summary_with_usage("summary", "2026-01-01T00:01:00Z", 500, None, true);
    let messages = [boundary, summary];

    assert_eq!(
        fallback_meter()
            .get_token(&session(), &messages, &empty_tools(), &glm(), true)
            .unwrap(),
        500
    );
    assert_eq!(
        fallback_meter()
            .get_last_api_usage(&session(), &messages)
            .unwrap()
            .map(|usage| usage.input_tokens),
        Some(500)
    );
}

#[test]
fn tail_anchor_is_adjusted_by_compact_delta_only_for_old_anchors() {
    let boundary = compact_boundary("boundary");
    let summary = summary_with_usage("summary", "2026-01-01T00:01:00Z", 500, Some(-300), false);
    let old_anchor = with_timestamp(
        assistant_message("old", usage(1_000, 50), false, false),
        "2026-01-01T00:00:00Z",
    );
    let messages = [boundary.clone(), summary.clone(), old_anchor.clone()];

    // 旧尾部锚点：输入 1000 - 300 = 700，输出 50 保持不变。
    assert_eq!(
        fallback_meter()
            .get_token(&session(), &messages, &empty_tools(), &glm(), true)
            .unwrap(),
        700
    );
    assert_eq!(
        fallback_meter()
            .get_token(&session(), &messages, &empty_tools(), &glm(), false)
            .unwrap(),
        750
    );
    let adjusted = fallback_meter()
        .get_last_api_usage(&session(), &messages)
        .unwrap()
        .expect("adjusted old anchor");
    assert_eq!(adjusted.input_tokens, 700);
    assert_eq!(adjusted.output_tokens, 50);

    // 替换之后新产生的助手回复使用新上下文测出的真实 usage，不再叠加旧修正量。
    let new_anchor = with_timestamp(
        assistant_message("new", usage(1_200, 60), false, false),
        "2026-01-01T00:02:00Z",
    );
    let messages = [boundary, summary, old_anchor, new_anchor];
    assert_eq!(
        fallback_meter()
            .get_token(&session(), &messages, &empty_tools(), &glm(), true)
            .unwrap(),
        1_200
    );
    assert_eq!(
        fallback_meter()
            .get_last_api_usage(&session(), &messages)
            .unwrap()
            .map(|usage| usage.input_tokens),
        Some(1_200)
    );
}

#[test]
fn anchor_only_compact_summary_ignores_tail_usage_anchors() {
    let boundary = compact_boundary("boundary");
    let summary = summary_with_usage("summary", "2026-01-01T00:01:00Z", 500, None, true);
    let tail = with_timestamp(
        assistant_message("tail", usage(1_000, 50), false, false),
        "2026-01-01T00:00:00Z",
    );
    let messages = [boundary, summary, tail];
    // 摘要锚点 500 + 尾部空内容消息的追加估算 0。
    assert_eq!(
        fallback_meter()
            .get_token(&session(), &messages, &empty_tools(), &glm(), true)
            .unwrap(),
        500
    );
    assert_eq!(
        fallback_meter()
            .get_last_api_usage(&session(), &messages)
            .unwrap()
            .map(|usage| usage.input_tokens),
        Some(500)
    );
}

#[test]
fn estimate_breakdown_reports_the_anchor() {
    let sample = usage(100, 50);
    let anchor = assistant_message("anchor", sample, false, false);
    let appended = text_message("appended", Message::User, &"x".repeat(400));
    let messages = [anchor, appended];

    let breakdown = fallback_meter()
        .estimate_breakdown(&session(), &messages, &empty_tools(), &glm(), false)
        .unwrap();
    assert_eq!(breakdown.anchor.source, AnchorSource::ApiUsage);
    assert_eq!(breakdown.anchor.base_tokens, 150);
    assert_eq!(breakdown.anchor.index, Some(0));
    assert_eq!(breakdown.appended_rough_tokens, 100);
    assert_eq!(breakdown.total_tokens, 250);
    assert!(!breakdown.fallback);

    let messages = [text_message("only", Message::User, &"x".repeat(400))];
    let breakdown = fallback_meter()
        .estimate_breakdown(&session(), &messages, &empty_tools(), &glm(), false)
        .unwrap();
    assert_eq!(breakdown.anchor.source, AnchorSource::Rough);
    assert_eq!(breakdown.anchor.index, None);
    assert_eq!(breakdown.total_tokens, 100);
    assert!(breakdown.fallback);
}

// —— 构成分解 ——

#[test]
fn analyze_context_attributes_blocks_to_their_owner() {
    let mut user = text_message("user", Message::User, &"u".repeat(400));
    body(&mut user).content.push(MessageBlock::ToolUse {
        id: ToolCallId::new("tool-1"),
        name: "Read".into(),
        input: serde_json::json!({"file_path": "a.txt"}),
    });
    body(&mut user).content.push(MessageBlock::ToolUse {
        id: ToolCallId::new("tool-2"),
        name: "Read".into(),
        input: serde_json::json!({"file_path": "a.txt"}),
    });
    let tool_result = block_message(
        "tool-result",
        Message::Tool,
        vec![MessageBlock::ToolResult {
            tool_use_id: ToolCallId::new("tool-1"),
            content: serde_json::json!("r".repeat(400)),
            is_error: false,
        }],
    );
    let attachment = attachment_message("attachment", "file", serde_json::json!("a".repeat(400)));
    let assistant = text_message("assistant", Message::Assistant, &"s".repeat(400));
    let messages = [user, tool_result, attachment, assistant];

    let stats = fallback_meter().analyze_context(&glm(), &messages);
    // 人类消息只算文本块：tool_use 归工具请求，附件消息单独计数。
    assert_eq!(stats.human_messages, 100);
    assert_eq!(stats.assistant_messages, 100);
    assert_eq!(stats.tool_results.get("Read").copied(), Some(100));
    assert!(stats.tool_requests.get("Read").copied().unwrap_or_default() > 0);
    assert_eq!(stats.attachments.get("file").copied(), Some(1));
    // 同一文件被读两次：可省 token = floor(total/count) × (count-1)。
    let duplicate = stats.duplicate_file_reads.get("a.txt").expect("重复读取");
    assert_eq!(duplicate.count, 2);
    let per_read = stats.tool_requests["Read"] / 2;
    assert_eq!(duplicate.tokens, per_read);
    // 总计覆盖全部内容，含附件消息。
    assert_eq!(
        stats.total,
        stats.human_messages
            + stats.assistant_messages
            + stats.tool_requests.values().sum::<u64>()
            + stats.tool_results.values().sum::<u64>()
            + 100
    );
}

// —— 模型窗口 ——

#[test]
fn breakdown_by_type_splits_tools_and_attachment_types() {
    let call = block_message(
        "call",
        Message::Assistant,
        vec![MessageBlock::ToolUse {
            id: ToolCallId::new("tool-1"),
            name: "Read".into(),
            input: serde_json::json!({"file_path": "a.txt"}),
        }],
    );
    let other_call = block_message(
        "call-2",
        Message::Assistant,
        vec![MessageBlock::ToolUse {
            id: ToolCallId::new("tool-2"),
            name: "Bash".into(),
            input: serde_json::json!({"command": "ls"}),
        }],
    );
    let result = block_message(
        "result",
        Message::Tool,
        vec![MessageBlock::ToolResult {
            tool_use_id: ToolCallId::new("tool-1"),
            content: serde_json::json!("r".repeat(400)),
            is_error: false,
        }],
    );
    let file_attachment =
        attachment_message("attachment-1", "file", serde_json::json!("a".repeat(400)));
    let image_attachment =
        attachment_message("attachment-2", "image", serde_json::json!("b".repeat(400)));
    let messages = [call, other_call, result, file_attachment, image_attachment];

    let breakdown = fallback_meter().breakdown_by_type(&glm(), &messages);
    // 工具按名拆分：调用与结果各自累计，未出现结果的工具结果为 0。
    let names: Vec<&str> = breakdown
        .tool_calls
        .iter()
        .map(|item| item.name.as_str())
        .collect();
    assert_eq!(names, ["Bash", "Read"]);
    let read = &breakdown.tool_calls[1];
    assert_eq!(read.name, "Read");
    assert!(read.call_tokens > 0);
    assert_eq!(read.result_tokens, 100);
    let bash = &breakdown.tool_calls[0];
    assert!(bash.call_tokens > 0);
    assert_eq!(bash.result_tokens, 0);
    // 附件按类型拆 token：文本类附件按内容计，图片走保守常量。
    let attachments: Vec<(&str, u64)> = breakdown
        .attachments
        .iter()
        .map(|item| (item.name.as_str(), item.tokens))
        .collect();
    assert_eq!(attachments[0], ("file", 100));
    assert_eq!(attachments[1].0, "image");
    assert!(attachments[1].1 > 0);
}

#[test]
fn context_window_is_model_aware() {
    let meter = fallback_meter();
    let session = session();
    assert_eq!(
        meter
            .get_effective_context_window_size(&session, &model_ref("claude-sonnet"))
            .unwrap()
            .context_window,
        200_000
    );
    assert_eq!(
        meter
            .get_effective_context_window_size(&session, &model_ref("unknown"))
            .unwrap()
            .context_window,
        200_000
    );
}

#[test]
fn context_window_recognises_large_windows() {
    assert_eq!(
        fallback_meter()
            .get_effective_context_window_size(&session(), &model_ref("gemini-2.5-pro"))
            .unwrap()
            .context_window,
        1_000_000
    );
}

// —— 未落地提供方的降级口径 ——

#[test]
fn categories_without_providers_fail_instead_of_inventing_numbers() {
    let meter = fallback_meter();
    let opts = context_management_contracts::context::CategoryOpts {
        model: glm(),
        tools: empty_tools(),
        cwd: None,
    };
    assert_eq!(
        meter
            .get_token_category(&session(), TokenCategory::Tools, &opts)
            .unwrap(),
        0
    );
    for category in [
        TokenCategory::SystemPrompt,
        TokenCategory::Memory,
        TokenCategory::Skill,
        TokenCategory::Agents,
        TokenCategory::Messages,
    ] {
        assert!(
            matches!(
                meter.get_token_category(&session(), category, &opts),
                Err(MeterError::EstimateFailed(_))
            ),
            "category={category:?} 的提供方未落地时必须上报不可用"
        );
    }

    // 明细只给空种子：具体条目由各业务域订阅 `post/context/analyze` 回填。
    let details = meter
        .get_token_details(&session(), &model_ref("claude-sonnet"))
        .expect("details seed must be available");
    assert!(details.memory_files.is_empty());
    assert!(details.mcp_tools.is_empty());
    assert!(details.agents.is_empty());
    assert!(details.skill_info.is_empty());
    assert_eq!(
        meter.count_tokens_via_api(&session(), &[], None),
        Err(CountTokensError::ApiUnavailable)
    );
}

// —— 热路径不记日志 ——

/// 最小的 tracing subscriber：按发生顺序收集事件正文，用来断言热路径没有输出。
#[derive(Default)]
struct EventCapture(Mutex<Vec<String>>);

impl tracing::Subscriber for EventCapture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1_u64)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut message = String::new();
        // message 字段以 `fmt::Arguments` 记录，经 `record_debug` 到达这里。
        event.record(
            &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                if field.name() == "message" {
                    message = format!("{value:?}").trim_matches('"').to_owned();
                }
            },
        );
        self.0.lock().unwrap().push(message);
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

#[test]
fn per_request_queries_do_not_log() {
    // 窗口解析、估算与未落地提供方的降级每次模型请求都会发生，属于正常流程：只返回结果，
    // 不记日志。注册 dispatcher 时 tracing-core 会把线程最大级别提到 TRACE（默认 OFF），
    // 无需手动放开。
    let meter = fallback_meter();
    let opts = CategoryOpts {
        model: glm(),
        tools: empty_tools(),
        cwd: None,
    };
    let capture = Arc::new(EventCapture::default());
    tracing::subscriber::with_default(Arc::clone(&capture), || {
        meter
            .get_effective_context_window_size(&session(), &glm())
            .unwrap();
        meter
            .estimate_breakdown(&session(), &[], &empty_tools(), &glm(), false)
            .unwrap();
        let _ = meter.get_last_api_usage(&session(), &[]);
        let _ = meter.get_token_category(&session(), TokenCategory::Memory, &opts);
        let _ = meter.get_token_details(&session(), &glm());
        let _ = meter.count_tokens_via_api(&session(), &[], None);
    });

    assert!(
        capture.0.lock().unwrap().is_empty(),
        "per-request queries must not log, got: {:?}",
        capture.0.lock().unwrap()
    );
}

/// 依赖其他业务域的分类（skill / agents）在 meter 侧不取数：一律按错误返回，
/// 由调用方经 `post/context/analyze` 回填明细后汇总，不把「没有数据源」当成 0 token。
#[test]
fn cross_domain_categories_fail_and_details_are_an_empty_seed() {
    let meter = ContextTokenMeter::without_tokenizer();
    let opts = CategoryOpts {
        model: glm(),
        tools: Vec::new(),
        cwd: None,
    };

    for category in [TokenCategory::Skill, TokenCategory::Agents] {
        assert!(
            matches!(
                meter.get_token_category(&session(), category, &opts),
                Err(MeterError::EstimateFailed(_))
            ),
            "{category:?} without a root view must fail rather than report zero"
        );
    }
    // 明细是空种子，不依赖根视图；分类值由业务域回填明细后汇总。
    assert!(
        meter
            .get_token_details(&session(), &glm())
            .expect("details seed must be available")
            .skill_info
            .is_empty()
    );
}
