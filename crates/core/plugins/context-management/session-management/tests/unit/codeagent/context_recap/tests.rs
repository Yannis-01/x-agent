//! `context-recap` 的规则单元测试：轮次门控（AR-RECAP-01）、消息窗口（AR-RECAP-02）、提示词
//! （AR-RECAP-03）、磁盘回退（AR-RECAP-04）、埋点口径（AR-RECAP-05）与离场摘要（AR-AWAY-01/02）。
//!
//! 会话消息视图用 `support::FakeSession`；模型用 `support::fake_model` 的真实 `LlmRuntime` 加
//! 假适配器，请求内容与调用上下文都从录下的记录断言；磁盘回退用 `support::transcript_service`
//! 的内存后端。

use context_management_contracts::session::AttachmentMessageExt;
use context_management_contracts::session::MessageExt;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use configuration_and_feature_flags_contracts::settings::{
    ConfigLayer, ConfigSource, Document, EffectiveHash, LayerHash, LayerStatus, SettingsValue,
    WorkspaceConfigView,
};
use context_management_contracts::ToolCallId;
use context_management_contracts::context::context_token_meter::{
    AttachmentEstimator, CategoryOpts, ContextTokenMeterApi, ContextWindowLimits, CountTokensError,
    MeterError, NormalizedTokenUsage, TokenCategory, TokenDetails, TokenEstimate,
};
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{AttachmentMessage, Message, MessageBlock, MessageId};
use core_contracts::{CancellationToken, ModelRole};
use model_access_contracts::inference::ToolSchema;
use serde_json::json;

use super::*;
use crate::codeagent::context_recap::FixedGlobalLanguage;
use crate::codeagent::context_recap::config::{
    AUTO_RECAP_ENABLED_KEY, LANGUAGE_KEY, auto_recap_enabled, global_language_from_view,
};
use crate::support::fake_model::{
    FakeModel, ModelCallLog, RecordedModelCall, Reply, empty_catalog, fake_catalog, fake_model,
    recorded_calls,
};
use crate::support::{
    FakeSession, InMemoryBackend, assistant_message, compact_boundary, message, model_ref,
    transcript_service, user_message,
};

fn sid(name: &str) -> SessionId {
    SessionId::from(name)
}

/// 一条完整轮次：用户提问 + 助手回复。
fn turn(index: usize) -> Vec<Message> {
    vec![
        user_message(&format!("u{index}"), &format!("问题 {index}")),
        assistant_message(&format!("a{index}"), &format!("回答 {index}")),
    ]
}

/// `count` 个完整轮次的消息视图。
fn conversation(count: usize) -> Vec<Message> {
    (1..=count).flat_map(turn).collect()
}

/// 内存消息视图已就绪的假会话存储。
fn session_with(messages: Vec<Message>) -> FakeSession {
    let session = FakeSession::new();
    let session_id = sid("s");
    session.register(&session_id);
    session.set_messages(messages);
    session
}

/// 把假会话存储包成 Cordis 服务句柄。
fn session_service(session: &FakeSession) -> Arc<SessionService> {
    Arc::new(SessionService {
        api: Box::new(session.clone()),
    })
}

/// 接入了假模型目录的业务实例，以及全部假模型共用的调用记录。
fn recap_with(session: &FakeSession, models: Vec<FakeModel>) -> (ContextRecap, ModelCallLog) {
    let calls = models[0].calls();
    let catalog = Arc::new(fake_catalog(&models));
    let recap = ContextRecap::new(session_service(session), None, Some(catalog));
    (recap, calls)
}

/// 假模型收到的一条消息请求：系统提示。
fn prompt_of(call: &RecordedModelCall) -> &str {
    match call.messages.first() {
        Some(KernelMessage::System(prompt)) => prompt,
        other => panic!("首条消息应是系统提示，实际：{other:?}"),
    }
}

/// 假模型收到的一条消息请求：窗口正文。
fn transcript_of(call: &RecordedModelCall) -> &str {
    match call.messages.get(1) {
        Some(KernelMessage::User(text)) => text,
        other => panic!("第二条消息应是窗口正文，实际：{other:?}"),
    }
}

/// 磁盘读取形态的一条消息条目（`codec::project` 的输入）；`role` 是条目顶层的 `type`。
fn disk_message(index: usize, role: &str, text: &str) -> serde_json::Value {
    json!({
        "type": role,
        "uuid": format!("u{index}"),
        "timestamp": "t",
        "cwd": "/w",
        "message": {"id": format!("m{index}"), "role": role, "content": [{"type": "text", "text": text}]},
        "isUserPrompt": role == "user",
    })
}

/// 等到假模型被调用 `count` 次；超时返回目前已记录的调用数。
async fn calls_settled_at(calls: &ModelCallLog, count: usize) -> usize {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if recorded_calls(calls).len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .ok();
    recorded_calls(calls).len()
}

// ─── 轮次门控（AR-RECAP-01） ───────────────────────────────────────────────────

#[tokio::test]
async fn two_complete_turns_are_still_below_the_gate() {
    let log = ModelCallLog::default();
    let session = session_with(conversation(2));
    let (recap, calls) = recap_with(
        &session,
        vec![fake_model(
            "main",
            ModelRole::Main,
            Reply::Text("unused"),
            &log,
        )],
    );
    assert_eq!(count_recap_turns(&session.messages_snapshot()), 4);

    let error = recap
        .generate_recap(&sid("s"), None, None, "op-1".into(), None, None)
        .await
        .unwrap_err();

    assert_eq!(error, RecapError::NoTurn(NO_ENOUGH_MESSAGE.to_owned()));
    assert!(
        recorded_calls(&calls).is_empty(),
        "轮次不足时不得发起模型调用"
    );
}

#[tokio::test]
async fn user_sends_count_towards_the_gate() {
    // 3 轮完整对话：3 次模型回复加 3 次用户输入，正好达到 5 轮。
    let log = ModelCallLog::default();
    let session = session_with(conversation(3));
    let (recap, calls) = recap_with(
        &session,
        vec![fake_model(
            "main",
            ModelRole::Main,
            Reply::Text("回顾"),
            &log,
        )],
    );

    let generated = recap
        .generate_recap(&sid("s"), None, None, "op-1".into(), None, None)
        .await;

    assert_eq!(generated, Ok("回顾".to_owned()));
    assert_eq!(recorded_calls(&calls).len(), 1);
}

#[tokio::test]
async fn an_unanswered_user_send_still_counts_as_a_turn() {
    let log = ModelCallLog::default();
    let mut messages = conversation(2);
    messages.push(user_message("u3", "还没有回复的提问"));
    let session = session_with(messages);
    let (recap, calls) = recap_with(
        &session,
        vec![fake_model(
            "main",
            ModelRole::Main,
            Reply::Text("回顾"),
            &log,
        )],
    );

    assert_eq!(count_recap_turns(&session.messages_snapshot()), 5);
    assert_eq!(
        recap
            .generate_recap(&sid("s"), None, None, "op-1".into(), None, None)
            .await,
        Ok("回顾".to_owned())
    );
    assert_eq!(recorded_calls(&calls).len(), 1);
}

#[tokio::test]
async fn attachments_and_boundaries_do_not_count_as_user_turns() {
    let log = ModelCallLog::default();
    let mut messages = conversation(2);
    for index in 0..2 {
        messages.push(attachment_message(
            &format!("attach{index}"),
            "system-reminder",
            "system reminder",
        ));
    }
    messages.push(compact_boundary("boundary"));
    let session = session_with(messages);
    let (recap, calls) = recap_with(
        &session,
        vec![fake_model(
            "main",
            ModelRole::Main,
            Reply::Text("unused"),
            &log,
        )],
    );

    assert_eq!(count_recap_turns(&session.messages_snapshot()), 4);
    assert_eq!(
        recap
            .generate_recap(&sid("s"), None, None, "op-1".into(), None, None)
            .await,
        Err(RecapError::NoTurn(NO_ENOUGH_MESSAGE.to_owned()))
    );
    assert!(recorded_calls(&calls).is_empty());
}

#[tokio::test]
async fn repeated_response_ids_and_api_error_messages_do_not_count_as_turns() {
    let log = ModelCallLog::default();
    let mut messages = conversation(1);
    // 同一 API response 的重复记录只算一轮。
    messages.push(assistant_message("a1", "重复记录"));
    messages.push(assistant_message("a1", "重复记录"));
    // API 错误消息不计数。
    let mut api_error = assistant_message("a4", "上游失败");
    api_error.conversation_mut().unwrap().is_api_error = true;
    messages.push(api_error);
    let session = session_with(messages);
    let (recap, calls) = recap_with(
        &session,
        vec![fake_model(
            "main",
            ModelRole::Main,
            Reply::Text("unused"),
            &log,
        )],
    );

    let error = recap
        .generate_recap(&sid("s"), None, None, "op-1".into(), None, None)
        .await
        .unwrap_err();

    assert_eq!(error, RecapError::NoTurn(NO_ENOUGH_MESSAGE.to_owned()));
    assert!(recorded_calls(&calls).is_empty());
    assert_eq!(count_llm_turns(&session.messages_snapshot()), 1);
    assert_eq!(count_recap_turns(&session.messages_snapshot()), 2);
}

#[tokio::test]
async fn five_unique_assistant_ids_pass_the_gate() {
    let log = ModelCallLog::default();
    let mut messages = conversation(MIN_TURNS_FOR_RECAP);
    messages.push(assistant_message("a1", "重复记录"));
    let session = session_with(messages);
    let (recap, _) = recap_with(
        &session,
        vec![fake_model(
            "main",
            ModelRole::Main,
            Reply::Text("回顾"),
            &log,
        )],
    );

    assert_eq!(
        count_llm_turns(&session.messages_snapshot()),
        MIN_TURNS_FOR_RECAP
    );
    assert_eq!(
        recap
            .generate_recap(&sid("s"), None, None, "op-1".into(), None, None)
            .await
            .unwrap(),
        "回顾"
    );
}

// ─── 快路径与提示词（AR-RECAP-03） ─────────────────────────────────────────────

#[tokio::test]
async fn fast_path_sends_the_wrapped_prompt_with_the_main_loop_model() {
    let log = ModelCallLog::default();
    let session = session_with(conversation(MIN_TURNS_FOR_RECAP));
    let (recap, calls) = recap_with(
        &session,
        vec![
            fake_model(
                "main",
                ModelRole::Main,
                Reply::Text("在修登录，下一步跑测试。"),
                &log,
            ),
            fake_model("small", ModelRole::Small, Reply::Text("unused"), &log),
        ],
    );

    let text = recap
        .generate_recap(
            &sid("s"),
            Some(RecapTrigger::Manual),
            None,
            "op-2".into(),
            None,
            None,
        )
        .await
        .unwrap();

    assert_eq!(text, "在修登录，下一步跑测试。");
    let recorded = recorded_calls(&calls);
    let [call] = recorded.as_slice() else {
        panic!("回顾生成应恰好调用模型一次");
    };
    assert_eq!(call.model, "main", "取主循环模型，不取小模型");
    assert_eq!(prompt_of(call), RECAP_PROMPT_ZH);
    assert!(prompt_of(call).starts_with(NO_TOOLS_PREAMBLE));
    assert!(prompt_of(call).ends_with(NO_TOOLS_TRAILER));
    assert!(
        prompt_of(call).contains("不超过 60 字"),
        "提示词必须带字数与形态约束"
    );
    assert!(
        transcript_of(call).contains("问题 5"),
        "窗口正文必须在请求里"
    );
    assert_eq!(call.session_id.as_ref(), Some(&sid("s")));
    assert!(call.single_shot, "回顾生成只尝试一次");
}

#[tokio::test]
async fn language_override_selects_the_prompt_variant() {
    for (language, expected) in [("zh", RECAP_PROMPT_ZH), ("en", RECAP_PROMPT_EN)] {
        let log = ModelCallLog::default();
        let session = session_with(conversation(MIN_TURNS_FOR_RECAP));
        let (recap, calls) = recap_with(
            &session,
            vec![fake_model(
                "main",
                ModelRole::Main,
                Reply::Text("回顾"),
                &log,
            )],
        );

        recap
            .generate_recap(
                &sid("s"),
                None,
                None,
                "op-3".into(),
                Some(Language(language.to_owned())),
                None,
            )
            .await
            .unwrap();

        assert_eq!(
            prompt_of(&recorded_calls(&calls)[0]),
            expected,
            "language={language} 应命中对应提示词常量"
        );
    }
}

#[test]
fn language_resolution_follows_the_design_rule() {
    assert_eq!(
        PromptLanguage::resolve(None, None),
        PromptLanguage::Chinese,
        "两级都没有时缺省中文"
    );
    for zh in ["zh", "zh-cn", "chinese", " ZH ", ""] {
        assert_eq!(
            PromptLanguage::resolve(Some(&Language(zh.to_owned())), None),
            PromptLanguage::Chinese,
            "{zh:?} 应判为中文"
        );
    }
    for en in ["en", "en-us", "ja"] {
        assert_eq!(
            PromptLanguage::resolve(Some(&Language(en.to_owned())), None),
            PromptLanguage::English,
            "{en:?} 应判为英文"
        );
    }
}

/// 语言优先级：调用方覆写 > 全局配置 > 缺省中文。
#[test]
fn language_priority_prefers_override_then_global() {
    let global_en = Language("en".to_owned());
    let global_zh = Language("zh".to_owned());
    let override_zh = Language("zh".to_owned());
    let override_en = Language("en".to_owned());
    let cases = [
        (
            "覆写压过全局",
            Some(&override_zh),
            Some(&global_en),
            PromptLanguage::Chinese,
        ),
        (
            "覆写压过全局（反向）",
            Some(&override_en),
            Some(&global_zh),
            PromptLanguage::English,
        ),
        (
            "没有覆写时用全局",
            None,
            Some(&global_en),
            PromptLanguage::English,
        ),
        (
            "全局是空串按未设置处理",
            None,
            Some(&Language(String::new())),
            PromptLanguage::Chinese,
        ),
        ("两级都没有缺省中文", None, None, PromptLanguage::Chinese),
    ];
    for (name, override_language, global_language, expected) in cases {
        assert_eq!(
            PromptLanguage::resolve(override_language, global_language),
            expected,
            "{name}"
        );
    }
}

#[test]
fn every_prompt_is_wrapped_by_the_no_tools_markers() {
    for prompt in [
        RECAP_PROMPT_ZH,
        RECAP_PROMPT_EN,
        RECAP_PROMPT_DISK_ZH,
        RECAP_PROMPT_DISK_EN,
        AWAY_PROMPT_ZH,
        AWAY_PROMPT_EN,
    ] {
        assert!(
            prompt.starts_with(NO_TOOLS_PREAMBLE),
            "提示词必须以 NO_TOOLS_PREAMBLE 开头：{prompt}"
        );
        assert!(
            prompt.ends_with(NO_TOOLS_TRAILER),
            "提示词必须以 NO_TOOLS_TRAILER 结尾：{prompt}"
        );
    }
    // 英文版文案仍是「用中文写」。
    assert!(RECAP_PROMPT_EN.contains("Write 1-2 sentences in Chinese"));
    assert!(RECAP_PROMPT_EN.contains("no more than 60 characters"));
    assert!(RECAP_PROMPT_DISK_EN.contains("no more than 60 characters"));
    assert!(RECAP_PROMPT_DISK_ZH.contains("如果内容不足以推断用户的任务与目标"));
}

// ─── 失败与取消映射 ───────────────────────────────────────────────────────────

#[tokio::test]
async fn model_failures_map_to_api_errors() {
    let log = ModelCallLog::default();
    let session = session_with(conversation(MIN_TURNS_FOR_RECAP));
    let (recap, _) = recap_with(
        &session,
        vec![fake_model("main", ModelRole::Main, Reply::Fail, &log)],
    );

    let error = recap
        .generate_recap(&sid("s"), None, None, "op-4".into(), None, None)
        .await
        .unwrap_err();

    assert!(matches!(error, RecapError::Api(_)), "模型失败应映射 Api");
}

#[tokio::test]
async fn blank_and_non_text_replies_map_to_failed() {
    for reply in [Reply::Text("   "), Reply::Tool] {
        let log = ModelCallLog::default();
        let session = session_with(conversation(MIN_TURNS_FOR_RECAP));
        let (recap, _) = recap_with(
            &session,
            vec![fake_model("main", ModelRole::Main, reply, &log)],
        );

        let error = recap
            .generate_recap(&sid("s"), None, None, "op-5".into(), None, None)
            .await
            .unwrap_err();

        assert_eq!(error, RecapError::Failed, "空文本与非文本回复都应 Failed");
    }
}

#[tokio::test]
async fn a_missing_catalog_fails_the_generation() {
    let session = session_with(conversation(MIN_TURNS_FOR_RECAP));
    let without_catalog = ContextRecap::without_catalog(session_service(&session), None);
    let empty = empty_catalog(model_ref("missing"));
    let with_empty_catalog =
        ContextRecap::new(session_service(&session), None, Some(Arc::new(empty)));

    for recap in [without_catalog, with_empty_catalog] {
        let error = recap
            .generate_recap(&sid("s"), None, None, "op-6".into(), None, None)
            .await
            .unwrap_err();
        assert_eq!(error, RecapError::Failed);
    }
}

#[tokio::test]
async fn a_cancelled_signal_returns_aborted_without_calling_the_model() {
    let log = ModelCallLog::default();
    let session = session_with(conversation(MIN_TURNS_FOR_RECAP));
    let (recap, calls) = recap_with(
        &session,
        vec![fake_model(
            "main",
            ModelRole::Main,
            Reply::Text("unused"),
            &log,
        )],
    );
    let signal = CancellationToken::new();
    signal.cancel();

    let error = recap
        .generate_recap(&sid("s"), None, Some(signal), "op-7".into(), None, None)
        .await
        .unwrap_err();

    assert_eq!(error, RecapError::Aborted);
    assert!(recorded_calls(&calls).is_empty(), "已取消时不得调用模型");
}

#[tokio::test]
async fn an_in_flight_generation_is_aborted_by_the_signal() {
    let log = ModelCallLog::default();
    let session = session_with(conversation(MIN_TURNS_FOR_RECAP));
    let (recap, calls) = recap_with(
        &session,
        vec![fake_model("main", ModelRole::Main, Reply::Hang, &log)],
    );
    let signal = CancellationToken::new();
    let generation = {
        let recap = recap.clone();
        let signal = signal.clone();
        tokio::spawn(async move {
            recap
                .generate_recap(&sid("s"), None, Some(signal), "op-8".into(), None, None)
                .await
        })
    };
    assert_eq!(
        calls_settled_at(&calls, 1).await,
        1,
        "生成应已进行到模型调用"
    );

    let cancelled_at = Instant::now();
    signal.cancel();
    let result = tokio::time::timeout(Duration::from_secs(2), generation)
        .await
        .expect("取消后应立即返回")
        .unwrap();

    assert_eq!(result.unwrap_err(), RecapError::Aborted);
    assert!(
        cancelled_at.elapsed() < Duration::from_secs(1),
        "取消应中止模型调用，而不是等超时"
    );
}

// ─── 消息窗口（AR-RECAP-02） ───────────────────────────────────────────────────

#[test]
fn tool_results_are_truncated_to_a_prefix() {
    let long = "x".repeat(TOOL_RESULT_PREVIEW_CHARS + 50);
    let messages = vec![
        user_message("u1", "跑一下"),
        message(
            "t1",
            Message::Tool,
            vec![MessageBlock::ToolResult {
                tool_use_id: ToolCallId::new("toolu_1"),
                content: json!(long),
                is_error: false,
            }],
        ),
    ];

    let window = build_recap_messages(&messages);
    let [MessageBlock::ToolResult { content, .. }] = window[1].blocks() else {
        panic!("工具结果块必须保留");
    };
    let text = content.as_str().expect("工具结果应被截成字符串前缀");
    assert_eq!(
        text.chars().count(),
        TOOL_RESULT_PREVIEW_CHARS + 1,
        "前缀后只追加一个省略号"
    );
    assert!(text.starts_with(&"x".repeat(TOOL_RESULT_PREVIEW_CHARS)));
}

#[test]
fn system_reminder_attachments_are_dropped() {
    // 未登记类型的附件走文本标记兜底：元数据里带 system-reminder 的剔除；
    // 会话内容类附件（如 IDE 打开文件）按类型保留。
    let reminder = attachment_message(
        "att",
        "brand_new_attachment",
        "<system-reminder>budget</system-reminder>",
    );
    let plain = attachment_message("ide", "opened_file_in_ide", "打开的文件：main.rs");
    let messages = vec![
        user_message("u1", "hi"),
        reminder,
        plain,
        assistant_message("a1", "ok"),
    ];

    let window = build_recap_messages(&messages);

    assert!(
        window.iter().all(|message| message.head().id.0 != "att"),
        "system-reminder 类附件不得进入窗口"
    );
    assert!(
        window.iter().any(|message| message.head().id.0 == "ide"),
        "非提醒附件保留在窗口里"
    );
}

/// 进入窗口的会话内容附件：字符串内容就是正文，在回顾提示词里照实渲染，不再只留标记。
#[test]
fn content_attachments_render_their_text_in_the_prompt() {
    let window = build_recap_messages(&[
        user_message("u1", "hi"),
        attachment_message("steer", "steer", "先看这个"),
        assistant_message("a1", "ok"),
    ]);
    let prompt = render_window(&window);
    assert!(
        prompt.contains("user: 先看这个"),
        "the attachment text reaches the recap prompt: {prompt}"
    );
    assert!(!prompt.contains("[attachment]"), "{prompt}");
}

#[test]
fn long_conversations_keep_only_the_tail_turns() {
    let big = "字".repeat(2000);
    let mut messages = Vec::new();
    for index in 0..60 {
        messages.push(user_message(&format!("u{index}"), &big));
        messages.push(assistant_message(&format!("a{index}"), &big));
    }

    let window = build_recap_messages(&messages);

    assert!(
        window.len() < messages.len(),
        "超过 token 阈值的旧轮次应被截掉"
    );
    assert!(
        matches!(window[0], Message::User(_)),
        "窗口必须从完整轮次的起点开始"
    );
    assert_eq!(
        window.last().map(|message| message.head().id.0.as_str()),
        messages.last().map(|message| message.head().id.0.as_str()),
        "窗口结尾就是最新一条消息"
    );
    assert!(estimate_tokens(&window) >= MIN_TOKENS_FOR_RECAP);
    assert!(estimate_tokens(&window[..2]) < MIN_TOKENS_FOR_RECAP);
}

#[test]
fn a_window_without_turn_boundaries_falls_back_to_the_tail_slice() {
    let messages = (0..RECAP_FALLBACK_MESSAGES + 10)
        .map(|index| assistant_message(&format!("a{index}"), "片段"))
        .collect::<Vec<_>>();

    let window = build_recap_messages(&messages);

    assert_eq!(
        window.len(),
        RECAP_FALLBACK_MESSAGES,
        "异常时降级 slice(-30)"
    );
    assert_eq!(window[0].head().id.0, "a10");
}

#[test]
fn boundary_messages_are_not_conversation_content() {
    let boundary = compact_boundary("boundary");
    let messages = vec![
        user_message("u1", "hi"),
        boundary,
        assistant_message("a1", "ok"),
    ];

    let window = build_recap_messages(&messages);

    assert!(
        window
            .iter()
            .all(|message| message.head().id.0 != "boundary")
    );
}

// ─── 磁盘回退（AR-RECAP-04） ──────────────────────────────────────────────────

/// 只接入了转录回退的业务实例，返回实例与假模型调用记录。
fn recap_from_disk(
    session: &FakeSession,
    backend: &InMemoryBackend,
    models: Vec<FakeModel>,
) -> (ContextRecap, ModelCallLog) {
    let calls = models[0].calls();
    let catalog = Arc::new(fake_catalog(&models));
    let recap = ContextRecap::new(
        session_service(session),
        Some(transcript_service(backend)),
        Some(catalog),
    );
    (recap, calls)
}

#[tokio::test]
async fn disk_fallback_generates_from_the_transcript() {
    let log = ModelCallLog::default();
    let session = session_with(Vec::new());
    let backend = InMemoryBackend::new();
    backend.seed(
        &sid("s"),
        vec![
            disk_message(1, "user", "问题"),
            disk_message(2, "assistant", "回答"),
        ],
    );
    let (recap, calls) = recap_from_disk(
        &session,
        &backend,
        vec![fake_model(
            "main",
            ModelRole::Main,
            Reply::Text("在修登录。"),
            &log,
        )],
    );

    let text = recap
        .generate_recap(&sid("s"), None, None, "op-9".into(), None, None)
        .await
        .unwrap();

    assert_eq!(text, "在修登录。");
    let recorded = recorded_calls(&calls);
    let [call] = recorded.as_slice() else {
        panic!("磁盘回退也应恰好调用模型一次");
    };
    assert_eq!(
        prompt_of(call),
        RECAP_PROMPT_DISK_ZH,
        "磁盘回退用磁盘版提示词"
    );
    assert!(transcript_of(call).contains("回答"));
}

#[tokio::test]
async fn disk_fallback_reports_no_turn_for_an_empty_transcript() {
    let log = ModelCallLog::default();
    let session = session_with(Vec::new());
    let backend = InMemoryBackend::new();
    // 会话已登记但没有任何条目：转录存在、内容为空。
    backend.seed(&sid("s"), Vec::new());
    let (recap, calls) = recap_from_disk(
        &session,
        &backend,
        vec![fake_model(
            "main",
            ModelRole::Main,
            Reply::Text("unused"),
            &log,
        )],
    );

    let error = recap
        .generate_recap(&sid("s"), None, None, "op-10".into(), None, None)
        .await
        .unwrap_err();

    assert_eq!(error, RecapError::NoTurn(NOTHING_TO_RECAP.to_owned()));
    assert!(recorded_calls(&calls).is_empty());
}

#[tokio::test]
async fn disk_fallback_reports_no_turn_when_the_transcript_is_missing() {
    let log = ModelCallLog::default();
    let session = session_with(Vec::new());
    // 没有登记任何会话：转录层路由失败。
    let backend = InMemoryBackend::new();
    let (recap, calls) = recap_from_disk(
        &session,
        &backend,
        vec![fake_model(
            "main",
            ModelRole::Main,
            Reply::Text("unused"),
            &log,
        )],
    );

    let error = recap
        .generate_recap(&sid("s"), None, None, "op-11".into(), None, None)
        .await
        .unwrap_err();

    assert_eq!(error, RecapError::NoTurn(NOTHING_TO_RECAP.to_owned()));
    assert!(recorded_calls(&calls).is_empty());
}

#[tokio::test]
async fn disk_fallback_reports_no_turn_without_a_transcript_service() {
    let log = ModelCallLog::default();
    let session = session_with(Vec::new());
    let catalog = Arc::new(fake_catalog(&[fake_model(
        "main",
        ModelRole::Main,
        Reply::Text("unused"),
        &log,
    )]));
    let calls = recorded_calls(&log);
    let recap = ContextRecap::without_transcripts(session_service(&session), Some(catalog));

    let error = recap
        .generate_recap(&sid("s"), None, None, "op-12".into(), None, None)
        .await
        .unwrap_err();

    assert_eq!(error, RecapError::NoTurn(NOTHING_TO_RECAP.to_owned()));
    assert!(calls.is_empty());
}

#[tokio::test]
async fn disk_fallback_reports_no_turn_without_a_session_id() {
    let log = ModelCallLog::default();
    let session = session_with(Vec::new());
    let backend = InMemoryBackend::new();
    let (recap, calls) = recap_from_disk(
        &session,
        &backend,
        vec![fake_model(
            "main",
            ModelRole::Main,
            Reply::Text("unused"),
            &log,
        )],
    );

    let error = recap
        .generate_recap(&sid(""), None, None, "op-13".into(), None, None)
        .await
        .unwrap_err();

    assert_eq!(error, RecapError::NoTurn(NOTHING_TO_RECAP.to_owned()));
    assert!(recorded_calls(&calls).is_empty());
}

// ─── 离场摘要（AR-AWAY-01/02/03） ─────────────────────────────────────────────

#[tokio::test]
async fn away_summary_returns_the_short_reply() {
    let log = ModelCallLog::default();
    let session = session_with(Vec::new());
    let (recap, calls) = recap_with(
        &session,
        vec![fake_model(
            "main",
            ModelRole::Main,
            Reply::Text("在修登录，下一步跑测试。"),
            &log,
        )],
    );

    // 离场摘要不设 5 轮门控：一轮也能生成。
    let text = recap
        .on_session_stop(&sid("s"), &conversation(1), None)
        .await;

    assert_eq!(text.as_deref(), Some("在修登录，下一步跑测试。"));
    let recorded = recorded_calls(&calls);
    let [call] = recorded.as_slice() else {
        panic!("离场摘要应恰好调用模型一次");
    };
    assert_eq!(prompt_of(call), AWAY_PROMPT_ZH);
    assert!(prompt_of(call).starts_with(NO_TOOLS_PREAMBLE));
    assert!(prompt_of(call).ends_with(NO_TOOLS_TRAILER));
    assert!(transcript_of(call).contains("问题 1"));
}

#[tokio::test]
async fn away_summary_is_skipped_for_empty_messages() {
    let log = ModelCallLog::default();
    let session = session_with(Vec::new());
    let (recap, calls) = recap_with(
        &session,
        vec![fake_model(
            "main",
            ModelRole::Main,
            Reply::Text("unused"),
            &log,
        )],
    );

    assert_eq!(recap.on_session_stop(&sid("s"), &[], None).await, None);
    assert!(recorded_calls(&calls).is_empty());
}

#[tokio::test]
async fn away_summary_is_skipped_when_auto_recap_is_disabled() {
    let log = ModelCallLog::default();
    let session = session_with(Vec::new());
    let (recap, calls) = recap_with(
        &session,
        vec![fake_model(
            "main",
            ModelRole::Main,
            Reply::Text("unused"),
            &log,
        )],
    );
    let recap = recap.with_auto_recap(false);

    assert_eq!(
        recap
            .on_session_stop(&sid("s"), &conversation(3), None)
            .await,
        None
    );
    assert!(recorded_calls(&calls).is_empty());
}

#[tokio::test]
async fn away_summary_reports_none_on_model_failures() {
    let log = ModelCallLog::default();
    let session = session_with(Vec::new());
    let (recap, _) = recap_with(
        &session,
        vec![fake_model("main", ModelRole::Main, Reply::Fail, &log)],
    );

    assert_eq!(
        recap
            .on_session_stop(&sid("s"), &conversation(2), Some(RecapTrigger::Auto))
            .await,
        None,
        "API 失败一律返回 None"
    );
}

#[test]
fn session_memory_is_prepended_only_when_present() {
    assert_eq!(away_prompt_with_memory("P", None), "P");
    assert_eq!(away_prompt_with_memory("P", Some("   ".into())), "P");
    assert_eq!(
        away_prompt_with_memory("P", Some(" 记忆内容 ".into())),
        "Session memory (broader context):\n记忆内容\n\nP"
    );
}

// ─── 附件噪声集合（AR-RECAP-02 的「剔 system-reminder」） ──────────────────────

/// 一条附件消息：`attachment_type` 是提供方类型（`subtype`），`content` 是元数据文本。
fn attachment_message(id: &str, attachment_type: &str, content: &str) -> Message {
    let mut message = Message::Attachment(AttachmentMessage::new(attachment_type, json!(content)));
    message.head_mut().id = MessageId(id.into());
    message
}

#[test]
fn noise_attachments_are_dropped_by_type() {
    for attachment_type in NOISE_ATTACHMENT_TYPES {
        let messages = vec![
            user_message("u1", "hi"),
            attachment_message("noise", attachment_type, "状态噪声"),
            assistant_message("a1", "ok"),
        ];

        let window = build_recap_messages(&messages);

        assert!(
            window.iter().all(|message| message.head().id.0 != "noise"),
            "{attachment_type} 属于提醒/计量/团队状态噪声，必须剔除"
        );
        assert_eq!(window.len(), 2, "其余会话内容保留");
    }
}

#[test]
fn content_attachments_are_kept_even_with_reminder_text() {
    // 内容类附件即使正文里出现 system-reminder 字样也按类型保留：类型判定优先于文本标记。
    let messages = vec![
        user_message("u1", "hi"),
        attachment_message(
            "ide",
            "opened_file_in_ide",
            "<system-reminder>打开的文件：main.rs</system-reminder>",
        ),
        assistant_message("a1", "ok"),
    ];

    assert!(
        build_recap_messages(&messages)
            .iter()
            .any(|message| message.head().id.0 == "ide"),
        "会话内容类附件必须保留"
    );
}

#[test]
fn unknown_attachment_types_fall_back_to_the_text_marker() {
    let plain = vec![
        user_message("u1", "hi"),
        attachment_message("plain", "brand_new_attachment", "打开的文件：main.rs"),
        assistant_message("a1", "ok"),
    ];
    assert!(
        build_recap_messages(&plain)
            .iter()
            .any(|message| message.head().id.0 == "plain"),
        "未知类型且没有提醒标记时必须保留"
    );

    let marked = vec![
        user_message("u1", "hi"),
        attachment_message(
            "marked",
            "brand_new_attachment",
            "<system-reminder>budget</system-reminder>",
        ),
        assistant_message("a1", "ok"),
    ];
    assert!(
        build_recap_messages(&marked)
            .iter()
            .all(|message| message.head().id.0 != "marked"),
        "未知类型的提醒标记兜底必须剔除"
    );
}

// ─── token 计量降级链 ─────────────────────────────────────────────────────────

/// 假计量服务：`estimate_messages` 返回脚本值，其余入口不会被窗口构建调用。
struct FakeMeter {
    result: Result<u64, MeterError>,
}

impl ContextTokenMeterApi for FakeMeter {
    fn get_token(
        &self,
        _session_id: &SessionId,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _model: &ModelRef,
        _input_only: bool,
    ) -> Result<u64, MeterError> {
        self.result.clone()
    }

    fn estimate_text(&self, _text: &str, _model: &ModelRef) -> Result<u64, MeterError> {
        self.result.clone()
    }

    fn estimate_messages(
        &self,
        _messages: &[Message],
        _model: &ModelRef,
    ) -> Result<u64, MeterError> {
        self.result.clone()
    }

    fn estimate_tools(&self, _tools: &[ToolSchema], _model: &ModelRef) -> Result<u64, MeterError> {
        self.result.clone()
    }

    fn estimate_attachment(
        &self,
        _attachment: &AttachmentMessage,
        _model: &ModelRef,
    ) -> Result<TokenEstimate, MeterError> {
        unreachable!("窗口构建不按附件计量")
    }

    fn get_last_api_usage(
        &self,
        _session_id: &SessionId,
        _messages: &[Message],
    ) -> Result<Option<NormalizedTokenUsage>, MeterError> {
        unreachable!("窗口构建不读 API 用量锚点")
    }

    fn get_effective_context_window_size(
        &self,
        _session_id: &SessionId,
        _model: &ModelRef,
    ) -> Result<ContextWindowLimits, MeterError> {
        unreachable!("窗口构建不查上下文窗口")
    }

    fn register_attachment_estimate(
        &self,
        _attachment_type: &str,
        _estimator: Box<dyn AttachmentEstimator>,
    ) -> Result<(), MeterError> {
        unreachable!("测试替身不注册预估器")
    }

    fn get_token_category(
        &self,
        _session_id: &SessionId,
        _category: TokenCategory,
        _opts: &CategoryOpts,
    ) -> Result<u64, MeterError> {
        unreachable!("窗口构建不做分类计量")
    }

    fn get_token_details(
        &self,
        _session_id: &SessionId,
        _model: &ModelRef,
    ) -> Result<TokenDetails, MeterError> {
        unreachable!("窗口构建不读分类明细")
    }

    fn count_tokens_via_api(
        &self,
        _session_id: &SessionId,
        _messages: &[Message],
        _tools: Option<&[ToolSchema]>,
    ) -> Result<u64, CountTokensError> {
        unreachable!("窗口构建不调用 countTokens")
    }
}

/// 把假计量服务包成 Cordis 服务句柄。
fn meter_service(result: Result<u64, MeterError>) -> ContextTokenMeterService {
    ContextTokenMeterService {
        api: Box::new(FakeMeter { result }),
    }
}

#[test]
fn the_meter_decides_the_turn_boundary() {
    let messages = conversation(3);
    let model = model_ref("main");

    // 粗估：3 轮加起来远不到 10000 token，窗口是全量。
    assert_eq!(
        build_recap_messages(&messages).len(),
        messages.len(),
        "粗估下窗口应包含全部轮次"
    );

    // meter 报出大数：第一轮（最后一轮）就超过阈值，窗口收缩到该轮。
    let big = meter_service(Ok(1_000_000));
    let window = build_window(&messages, Some((&big, &model)));
    assert_eq!(window.len(), 2, "meter 超过阈值时只保留最后一个完整轮次");
    assert_eq!(window[0].head().id.0, "u3");
    assert_eq!(window[1].head().id.0, "a3");

    // meter 报小数：达不到阈值，扩轮继续到底。
    let tiny = meter_service(Ok(1));
    assert_eq!(
        build_window(&messages, Some((&tiny, &model))).len(),
        messages.len(),
        "meter 低于阈值时窗口继续向前扩轮"
    );
}

#[test]
fn a_failing_meter_falls_back_to_the_rough_estimate() {
    let messages = conversation(3);
    let model = model_ref("main");
    let failing = meter_service(Err(MeterError::EstimateFailed("meter down".into())));

    assert_eq!(
        build_window(&messages, Some((&failing, &model))).len(),
        build_recap_messages(&messages).len(),
        "计量失败必须回退同一份粗估口径"
    );
    assert_eq!(
        measured_tokens(None, &messages),
        estimate_tokens(&messages),
        "计量来源缺席就是粗估"
    );
}

// ─── 配置门控（autoRecapEnabled） ─────────────────────────────────────────────

/// 构造一层配置：`value` 写进 `autoRecapEnabled`。
fn config_layer(source: ConfigSource, value: Option<SettingsValue>) -> ConfigLayer {
    let mut values = Document::new();
    if let Some(value) = value {
        values.insert(AUTO_RECAP_ENABLED_KEY.to_owned(), value);
    }
    ConfigLayer {
        source,
        status: LayerStatus::Included,
        values: Some(values),
        hash: Some(LayerHash::from_bytes([0; 32])),
    }
}

/// 一份工作区配置视图。
fn config_view(layers: Vec<ConfigLayer>) -> WorkspaceConfigView {
    WorkspaceConfigView {
        effective: BTreeMap::new(),
        effective_hash: EffectiveHash::from_bytes([0; 32]),
        layers,
        diagnostics: Vec::new(),
    }
}

#[test]
fn auto_recap_defaults_to_enabled() {
    assert!(
        auto_recap_enabled(&config_view(Vec::new())),
        "没有任何层时按默认启用"
    );
    assert!(
        auto_recap_enabled(&config_view(vec![config_layer(ConfigSource::Local, None)])),
        "键缺席时按默认启用"
    );
}

#[test]
fn auto_recap_reads_false_from_the_layers() {
    let view = config_view(vec![config_layer(
        ConfigSource::Local,
        Some(SettingsValue::from(false)),
    )]);
    assert!(
        !auto_recap_enabled(&view),
        "Local 层写 false 必须关掉自动回顾"
    );
}

#[test]
fn later_layers_override_earlier_ones() {
    let user_true = config_layer(ConfigSource::User, Some(SettingsValue::from(true)));
    let local_false = config_layer(ConfigSource::Local, Some(SettingsValue::from(false)));

    // 视图里的层顺序不影响覆盖关系：Local 永远覆盖 User。
    assert!(!auto_recap_enabled(&config_view(vec![
        user_true.clone(),
        local_false.clone()
    ])));
    assert!(
        !auto_recap_enabled(&config_view(vec![local_false, user_true])),
        "覆盖顺序由配置源决定，不依赖视图里的排列"
    );
}

#[test]
fn a_type_mismatch_falls_back_to_the_default() {
    let view = config_view(vec![config_layer(
        ConfigSource::Local,
        Some(SettingsValue::from("yes")),
    )]);
    assert!(
        auto_recap_enabled(&view),
        "类型不符时回退默认（启用），不得当成 false"
    );
}

// ─── 全局语言（language） ─────────────────────────────────────────────────────

/// 构造一层配置：`value` 写进 `language`。
fn language_layer(source: ConfigSource, value: Option<SettingsValue>) -> ConfigLayer {
    let mut values = Document::new();
    if let Some(value) = value {
        values.insert(LANGUAGE_KEY.to_owned(), value);
    }
    ConfigLayer {
        source,
        status: LayerStatus::Included,
        values: Some(values),
        hash: Some(LayerHash::from_bytes([0; 32])),
    }
}

#[test]
fn global_language_defaults_to_unset() {
    assert_eq!(
        global_language_from_view(&config_view(Vec::new())),
        None,
        "没有任何层时全局语言未设置"
    );
    assert_eq!(
        global_language_from_view(&config_view(vec![language_layer(
            ConfigSource::Local,
            None
        )])),
        None,
        "键缺席时全局语言未设置"
    );
}

#[test]
fn global_language_reads_from_the_layers() {
    let en = global_language_from_view(&config_view(vec![language_layer(
        ConfigSource::Local,
        Some(SettingsValue::from("en")),
    )]));
    assert_eq!(en, Some(Language("en".to_owned())));

    // 后者覆盖前者：Local 覆盖 User。
    let overridden = global_language_from_view(&config_view(vec![
        language_layer(ConfigSource::User, Some(SettingsValue::from("zh"))),
        language_layer(ConfigSource::Local, Some(SettingsValue::from(" en "))),
    ]));
    assert_eq!(
        overridden,
        Some(Language("en".to_owned())),
        "高优先级层覆盖低优先级层，且去掉首尾空白"
    );
}

#[test]
fn blank_global_language_keeps_the_lower_layer() {
    let view = config_view(vec![
        language_layer(ConfigSource::User, Some(SettingsValue::from("en"))),
        language_layer(ConfigSource::Local, Some(SettingsValue::from("   "))),
    ]);
    assert_eq!(
        global_language_from_view(&view),
        Some(Language("en".to_owned())),
        "空串与空白按未设置处理，不覆盖低优先级层的值"
    );
}

#[test]
fn a_global_language_type_mismatch_is_skipped() {
    let view = config_view(vec![
        language_layer(ConfigSource::User, Some(SettingsValue::from("en"))),
        language_layer(ConfigSource::Local, Some(SettingsValue::from(true))),
    ]);
    assert_eq!(
        global_language_from_view(&view),
        Some(Language("en".to_owned())),
        "类型不符的层不贡献值，也不清掉低优先级层的值"
    );
}

// ─── 按会话单飞（DOF：同会话同时仅一个回顾在途） ──────────────────────────────

/// 生成路径读取的全局语言来自端口：配置 en 后缺省语言变英文，调用方覆写仍然压过全局。
#[tokio::test]
async fn resolve_language_honours_the_global_gate() {
    let recap = ContextRecap::without_catalog(session_service(&session_with(Vec::new())), None)
        .with_global_language_gate(Arc::new(FixedGlobalLanguage::new(Some(Language(
            "en".to_owned(),
        )))));
    assert_eq!(
        recap.resolve_language(&sid("s"), None).await,
        PromptLanguage::English,
        "配 language=en 后缺省语言是英文"
    );
    assert_eq!(
        recap
            .resolve_language(&sid("s"), Some(&Language("zh".to_owned())))
            .await,
        PromptLanguage::Chinese,
        "调用方覆写压过全局配置"
    );
    let unset = ContextRecap::without_catalog(session_service(&session_with(Vec::new())), None);
    assert_eq!(
        unset.resolve_language(&sid("s"), None).await,
        PromptLanguage::Chinese,
        "没有全局配置时缺省中文"
    );
}

#[test]
fn a_session_allows_only_one_recap_in_flight() {
    let session = session_with(Vec::new());
    let recap = ContextRecap::without_catalog(session_service(&session), None);

    let first = recap.try_begin_recap(&sid("s")).expect("首次领取应成功");
    assert!(
        recap.try_begin_recap(&sid("s")).is_none(),
        "同会话第二次领取必须失败"
    );
    // 克隆共享同一份在途集合：HTTP 处理器与自动路径看到的是同一个凭证池。
    assert!(
        recap.clone().try_begin_recap(&sid("s")).is_none(),
        "克隆必须共享在途集合"
    );
    assert!(
        recap.try_begin_recap(&sid("other")).is_some(),
        "不同会话互不影响"
    );

    drop(first);
    assert!(
        recap.try_begin_recap(&sid("s")).is_some(),
        "凭证释放后可以再次领取"
    );
}

#[tokio::test]
async fn an_in_flight_recap_skips_the_away_summary() {
    let log = ModelCallLog::default();
    let session = session_with(Vec::new());
    let (recap, calls) = recap_with(
        &session,
        vec![fake_model(
            "main",
            ModelRole::Main,
            Reply::Text("unused"),
            &log,
        )],
    );
    let guard = recap.try_begin_recap(&sid("s")).expect("首次领取应成功");

    assert_eq!(
        recap
            .on_session_stop(&sid("s"), &conversation(2), Some(RecapTrigger::Auto))
            .await,
        None,
        "同会话已有回顾在途时自动路径直接跳过"
    );
    assert!(recorded_calls(&calls).is_empty(), "跳过时不得调用模型");

    drop(guard);
    assert_eq!(
        recap
            .on_session_stop(&sid("s"), &conversation(2), Some(RecapTrigger::Auto))
            .await
            .as_deref(),
        Some("unused"),
        "凭证释放后自动路径恢复正常"
    );
}
