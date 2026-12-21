//! `session-meta-title` 的规则单元测试：占位标题过滤、显示优先级、AI 覆盖门控与
//! `pre/session-meta-change` 决策。
//!
//! 元数据端口用 `support::meta_service` 的假件（不经过 Cordis waterfall），因此门控直接调用
//! `guard_change_pre` 验证；waterfall 的真实装配由 `tests/plugin/` 覆盖。
//!
//! AI 标题生成用真实的模型目录 `LlmRuntime` 加假模型适配器验证：假适配器录下收到的请求，
//! 生成规则（选模、提示词、截断、透传、失败处理）都从这份记录断言。
//!
//! 描述按设计从会话消息视图抽取（AR-ST-01）：只取用户与助手的对话文本，多条消息取尾部、
//! 单条取头部；轮次取消信号中止模型调用。

use context_management_contracts::session::MessageExt;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{Duration, Instant};

use context_management_contracts::BoxFuture;
use context_management_contracts::ToolCallId;
use context_management_contracts::session::service::SessionMetaService;
use context_management_contracts::session::session_meta::{
    DeleteSessionMetaParams, MetaChangeDecision, MetaChangePayload, MetaChangeSource, MetaError,
    MetaReceipt, MetaSnapshot, MetaValue, SessionMetaApi, SetSessionMetaParams,
};
use context_management_contracts::session::session_meta_title::TitleSource;
use context_management_contracts::session::{Message, MessageBlock};
use core_contracts::SessionId;
use core_contracts::{CancellationToken, ErrorCategory, ModelRole};
use serde_json::{Value, json};

use super::*;
use crate::codeagent::context_recap::FixedGlobalLanguage;
use crate::support::fake_model::{
    FakeModel, ModelCallLog, Reply, empty_catalog, fake_catalog, fake_model, fake_selector,
    fixed_selector, recorded_calls, user_text,
};
use crate::support::{
    FakeLifecycle, FakeMetaApi, command_message, message, meta_service, model_ref, text_attachment,
    user_message,
};

fn sid(name: &str) -> SessionId {
    SessionId::from(name)
}

/// 一条 hook 结果消息：user 消息，来源细分 `hook_result`。
fn hook_result_message(id: &str, text: &str) -> Message {
    let mut message = message(
        id,
        Message::User,
        vec![MessageBlock::Text {
            text: text.to_owned(),
        }],
    );
    message.conversation_mut().unwrap().subtype = Some("hook_result".into());
    message
}

/// 构造一条 `pre/session-meta-change` 载荷（写入方默认为本插件）。
fn change(name: &str, value: Value, source: MetaChangeSource) -> MetaChangePayload {
    MetaChangePayload {
        session_id: sid("s"),
        name: name.to_owned(),
        plugin_name: PLUGIN_NAME.to_owned(),
        old_value: None,
        value,
        source,
    }
}

fn harness() -> (SessionMetaTitle, FakeMetaApi) {
    let (meta, fake) = meta_service();
    (SessionMetaTitle::new(meta), fake)
}

/// 读回当前会话在本插件键下的字段值。
async fn stored(fake: &FakeMetaApi, name: &str) -> Option<Value> {
    fake.get_session_meta(&sid("s"), PLUGIN_NAME, name)
        .await
        .unwrap()
}

#[tokio::test]
async fn placeholder_titles_are_not_persisted() {
    let (title, fake) = harness();
    let session = sid("s");
    for placeholder in [
        "TUI session: abc",
        "TUI:xyz",
        "opentui: 1",
        "New session",
        "untitled: 7",
        "",
        "   ",
    ] {
        title
            .save_custom_title(&session, placeholder, TitleSource::User, None)
            .await
            .unwrap();
        assert_eq!(
            stored(&fake, CUSTOM_TITLE).await,
            None,
            "占位标题不得落盘：{placeholder:?}"
        );
    }
}

#[tokio::test]
async fn custom_title_is_trimmed_and_persisted_under_the_plugin_name() {
    let (title, fake) = harness();
    let session = sid("s");
    title
        .save_custom_title(&session, "  Fix login  ", TitleSource::User, None)
        .await
        .unwrap();
    assert_eq!(stored(&fake, CUSTOM_TITLE).await, Some(json!("Fix login")));
    assert_eq!(
        title.title(&session).await.unwrap(),
        Some("Fix login".into())
    );
}

#[tokio::test]
async fn display_chain_prefers_custom_then_ai_then_first_prompt() {
    let (title, fake) = harness();
    // custom_title 优先。
    let named = sid("named");
    fake.insert_with_plugin(&named, PLUGIN_NAME, CUSTOM_TITLE, json!("user title"));
    fake.insert_with_plugin(&named, PLUGIN_NAME, AI_TITLE, json!("generated"));
    fake.insert_with_plugin(&named, PLUGIN_NAME, FIRST_PROMPT, json!("first prompt"));
    assert_eq!(
        title.title(&named).await.unwrap(),
        Some("user title".into())
    );

    // 占位 custom_title 降级到 ai_title。
    let generated = sid("generated");
    fake.insert_with_plugin(&generated, PLUGIN_NAME, CUSTOM_TITLE, json!("New session"));
    fake.insert_with_plugin(&generated, PLUGIN_NAME, AI_TITLE, json!("generated"));
    fake.insert_with_plugin(&generated, PLUGIN_NAME, FIRST_PROMPT, json!("first prompt"));
    assert_eq!(
        title.title(&generated).await.unwrap(),
        Some("generated".into())
    );

    // 没有有效 custom/ai 时回退首条提示。
    let prompt = sid("prompt");
    fake.insert_with_plugin(&prompt, PLUGIN_NAME, FIRST_PROMPT, json!("first prompt"));
    assert_eq!(
        title.title(&prompt).await.unwrap(),
        Some("first prompt".into())
    );

    // 全空时返回 None，由调用方回退到 `(session)`。
    assert_eq!(title.title(&sid("empty")).await.unwrap(), None);
}

#[test]
fn display_order_is_data_not_control_flow() {
    // AR-ST-06：显示链的顺序本身就是数据，扩展字段只需加表项。
    assert_eq!(
        TitleField::DISPLAY_ORDER,
        [TitleField::Custom, TitleField::Ai, TitleField::FirstPrompt]
    );
    assert_eq!(TitleField::Custom.name(), CUSTOM_TITLE);
    assert_eq!(TitleField::Ai.name(), AI_TITLE);
    assert_eq!(TitleField::FirstPrompt.name(), FIRST_PROMPT);
}

#[tokio::test]
async fn pre_write_gates_block_on_a_user_title() {
    let (title, fake) = harness();
    fake.insert_with_plugin(&sid("s"), PLUGIN_NAME, CUSTOM_TITLE, json!("user title"));
    assert!(
        title
            .gate_blocks(&sid("s"), GenerationGate::CustomTitlePresent)
            .await
            .unwrap()
    );
    assert!(
        !title
            .gate_blocks(&sid("s"), GenerationGate::AiTitlePresent)
            .await
            .unwrap()
    );
    assert!(
        title
            .any_gate_blocks(&sid("s"), &GenerationGate::PRE_WRITE)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn pre_write_gates_block_on_an_existing_ai_title() {
    let (title, fake) = harness();
    fake.insert_with_plugin(&sid("s"), PLUGIN_NAME, AI_TITLE, json!("generated"));
    assert!(
        title
            .gate_blocks(&sid("s"), GenerationGate::AiTitlePresent)
            .await
            .unwrap()
    );
    assert!(
        title
            .any_gate_blocks(&sid("s"), &GenerationGate::PRE_WRITE)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn pre_write_gates_pass_for_an_unnamed_session() {
    let (title, _) = harness();
    assert!(
        !title
            .any_gate_blocks(&sid("s"), &GenerationGate::PRE_WRITE)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn placeholder_custom_title_does_not_block_generation() {
    let (title, fake) = harness();
    fake.insert_with_plugin(&sid("s"), PLUGIN_NAME, CUSTOM_TITLE, json!("TUI:"));
    assert!(
        !title
            .any_gate_blocks(&sid("s"), &GenerationGate::PRE_WRITE)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn auto_title_is_rejected_when_the_user_already_named() {
    let (title, fake) = harness();
    let session = sid("s");
    title
        .save_custom_title(&session, "user title", TitleSource::User, None)
        .await
        .unwrap();
    let error = title
        .save_custom_title(&session, "auto title", TitleSource::Auto, None)
        .await
        .unwrap_err();
    assert!(
        matches!(error, MetaError::Rejected { name, .. } if name == CUSTOM_TITLE),
        "用户命名必须阻止系统自动命名"
    );
    assert_eq!(stored(&fake, CUSTOM_TITLE).await, Some(json!("user title")));
}

#[tokio::test]
async fn auto_title_replaces_a_placeholder_custom_title() {
    let (title, fake) = harness();
    let session = sid("s");
    fake.insert_with_plugin(&session, PLUGIN_NAME, CUSTOM_TITLE, json!("TUI:"));
    title
        .save_custom_title(&session, "auto title", TitleSource::Auto, None)
        .await
        .unwrap();
    assert_eq!(stored(&fake, CUSTOM_TITLE).await, Some(json!("auto title")));
}

#[tokio::test]
async fn ai_title_is_skipped_when_the_user_named_the_session() {
    let (title, fake) = harness();
    let session = sid("s");
    title
        .save_custom_title(&session, "user title", TitleSource::User, None)
        .await
        .unwrap();
    assert!(!title.save_ai_title(&session, "generated").await.unwrap());
    assert_eq!(stored(&fake, AI_TITLE).await, None);
    assert_eq!(
        title.title(&session).await.unwrap(),
        Some("user title".into())
    );
}

#[tokio::test]
async fn ai_title_is_persisted_once_and_kept_when_generation_runs_again() {
    let (title, fake) = harness();
    let session = sid("s");
    assert!(title.save_ai_title(&session, "generated").await.unwrap());
    assert_eq!(stored(&fake, AI_TITLE).await, Some(json!("generated")));
    assert!(!title.save_ai_title(&session, "regenerated").await.unwrap());
    assert_eq!(stored(&fake, AI_TITLE).await, Some(json!("generated")));
}

#[tokio::test]
async fn blank_ai_candidates_are_not_persisted() {
    let (title, fake) = harness();
    assert!(!title.save_ai_title(&sid("s"), "   ").await.unwrap());
    assert_eq!(stored(&fake, AI_TITLE).await, None);
}

#[tokio::test]
async fn first_prompt_is_recorded_and_blank_input_is_ignored() {
    let (title, fake) = harness();
    let session = sid("s");
    title
        .save_first_prompt(&session, "  first prompt ")
        .await
        .unwrap();
    assert_eq!(
        stored(&fake, FIRST_PROMPT).await,
        Some(json!("first prompt"))
    );
    title.save_first_prompt(&session, "   ").await.unwrap();
    assert_eq!(
        stored(&fake, FIRST_PROMPT).await,
        Some(json!("first prompt"))
    );
}

#[tokio::test]
async fn change_pre_rejects_ai_title_overwriting_a_user_title() {
    let (title, fake) = harness();
    fake.insert_with_plugin(&sid("s"), PLUGIN_NAME, CUSTOM_TITLE, json!("user title"));
    let decision = title
        .guard_change_pre(&change(AI_TITLE, json!("generated"), MetaChangeSource::Set))
        .await;
    assert!(matches!(decision, MetaChangeDecision::Reject { .. }));
}

/// 一组"不是覆盖式写 AI 标题"的载荷：写入方/字段/来源任一不符都应放行。
fn non_overwrite_cases() -> Vec<(&'static str, MetaChangePayload)> {
    let mut other_writer = change(AI_TITLE, json!("generated"), MetaChangeSource::Set);
    other_writer.plugin_name = "session-worktree".to_owned();
    vec![
        (
            "用户命名写入",
            change(CUSTOM_TITLE, json!("renamed"), MetaChangeSource::Set),
        ),
        (
            "删除 AI 标题",
            change(AI_TITLE, Value::Null, MetaChangeSource::Delete),
        ),
        (
            "首条提示写入",
            change(FIRST_PROMPT, json!("prompt"), MetaChangeSource::Set),
        ),
        ("其他写入方的同名键", other_writer),
    ]
}

#[tokio::test]
async fn change_pre_allows_non_overwrite_writes() {
    let (title, fake) = harness();
    fake.insert_with_plugin(&sid("s"), PLUGIN_NAME, CUSTOM_TITLE, json!("user title"));
    for (case, payload) in non_overwrite_cases() {
        assert!(
            matches!(
                title.guard_change_pre(&payload).await,
                MetaChangeDecision::Allow
            ),
            "应放行：{case}"
        );
    }
}

#[tokio::test]
async fn change_pre_allows_ai_title_when_the_session_is_unnamed() {
    let (title, _) = harness();
    assert!(matches!(
        title
            .guard_change_pre(&change(AI_TITLE, json!("generated"), MetaChangeSource::Set))
            .await,
        MetaChangeDecision::Allow
    ));
}

/// 一个总是失败的 `session-meta` 门面：验证投影不可读时门控拒绝覆盖而不是放行。
struct BrokenMeta;

impl SessionMetaApi for BrokenMeta {
    fn set_session_meta<'a>(
        &'a self,
        _params: SetSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        unreachable!("门控不写元数据")
    }

    fn get_session_meta<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _plugin_name: &'a str,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Option<MetaValue>, MetaError>> {
        let name = name.to_owned();
        Box::pin(async move {
            Err(MetaError::Persist {
                name,
                reason: "projection unavailable".to_owned(),
            })
        })
    }

    fn get_session_metas<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<MetaSnapshot, MetaError>> {
        unreachable!("门控只读单个字段")
    }

    fn delete_session_meta_key<'a>(
        &'a self,
        _params: DeleteSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        unreachable!("门控不删元数据")
    }

    fn delete_session_meta<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), MetaError>> {
        unreachable!("门控不删元数据")
    }
}

#[tokio::test]
async fn change_pre_rejects_ai_title_when_the_projection_is_unreadable() {
    let title = SessionMetaTitle::new(Arc::new(SessionMetaService {
        api: Box::new(BrokenMeta),
        lifecycle: Box::new(FakeLifecycle::default()),
    }));
    let decision = title
        .guard_change_pre(&change(AI_TITLE, json!("generated"), MetaChangeSource::Set))
        .await;
    assert!(
        matches!(decision, MetaChangeDecision::Reject { .. }),
        "读不到用户命名时不能放行 AI 覆盖"
    );
}

// ─── AI 标题生成 ───────────────────────────────────────────────────────────────

/// 接入了给定假模型目录的标题门面。
fn generating(models: Vec<FakeModel>) -> (SessionMetaTitle, FakeMetaApi, ModelCallLog) {
    let (meta, fake) = meta_service();
    let runtime = Arc::new(fake_catalog(&models));
    let selector = Arc::new(fake_selector(&models));
    let calls = models[0].calls();
    let title = SessionMetaTitle::with_catalog(meta, runtime).with_model_selector(selector);
    (title, fake, calls)
}

/// 由若干条对话文本构成的描述，每条文本相当于一条会话消息。
fn conversation(texts: &[&str]) -> ConversationText {
    ConversationText::from_texts(texts).expect("description should not be blank")
}

/// 给测试装配加上固定偏好语言，省去每处重新拼装。
trait WithLanguage {
    fn language(self, language: Option<Language>) -> Self;
}

impl WithLanguage for (SessionMetaTitle, FakeMetaApi, ModelCallLog) {
    fn language(self, language: Option<Language>) -> Self {
        let (title, fake, calls) = self;
        (
            title.with_global_language_gate(Arc::new(FixedGlobalLanguage::new(language))),
            fake,
            calls,
        )
    }
}

/// 没有发出取消的信号。
fn running() -> CancellationToken {
    CancellationToken::new()
}

#[tokio::test]
async fn generate_title_persists_the_model_reply_as_ai_title() {
    let log = ModelCallLog::default();
    let (title, fake, _) = generating(vec![fake_model(
        "main",
        ModelRole::Main,
        Reply::Text(r#"{"title": "Fix login flow"}"#),
        &log,
    )]);
    let session = sid("s");
    assert_eq!(
        title
            .generate_title(
                &session,
                &conversation(&["why does login fail"]),
                &running()
            )
            .await
            .unwrap(),
        Some("Fix login flow".to_owned())
    );
    assert_eq!(stored(&fake, AI_TITLE).await, Some(json!("Fix login flow")));
    assert_eq!(
        title.title(&session).await.unwrap(),
        Some("Fix login flow".into())
    );
}

#[tokio::test]
async fn a_placeholder_model_reply_is_not_persisted_as_ai_title() {
    let log = ModelCallLog::default();
    let (title, fake, _) = generating(vec![fake_model(
        "main",
        ModelRole::Main,
        Reply::Text(r#"{"title": "New session"}"#),
        &log,
    )]);
    let session = sid("s");
    assert_eq!(
        title
            .generate_title(
                &session,
                &conversation(&["why does login fail"]),
                &running()
            )
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        stored(&fake, AI_TITLE).await,
        None,
        "占位标题不得写成 ai_title，否则会掩盖后续生成"
    );
    assert_eq!(title.title(&session).await.unwrap(), None);
}

#[tokio::test]
async fn generate_title_sends_the_title_prompt_with_a_bounded_budget() {
    let log = ModelCallLog::default();
    let (title, _, calls) = generating(vec![fake_model(
        "main",
        ModelRole::Main,
        Reply::Text(r#"{"title": "Fix login"}"#),
        &log,
    )]);
    let session = sid("s");
    title
        .generate_title(
            &session,
            &conversation(&["why does login fail"]),
            &running(),
        )
        .await
        .unwrap();
    let recorded = recorded_calls(&calls);
    let [call] = recorded.as_slice() else {
        panic!("标题生成应恰好调用模型一次");
    };
    assert_eq!(
        call.messages,
        [
            KernelMessage::System(format!(
                "{TITLE_PROMPT}{TITLE_LANGUAGE_FOLLOW_USER}{TITLE_OUTPUT_FORMAT}"
            )),
            KernelMessage::User("why does login fail".to_owned()),
        ]
    );
    assert_eq!(call.remaining_tokens, TITLE_OUTPUT_MAX_TOKENS);
    // 思考模型的推理 token 也算进输出预算：预算太小会把正文挤掉（正文为空、`length` 截断）。
    assert!(
        call.remaining_tokens >= 256_u64,
        "输出预算要为思考留余量，当前 {}",
        call.remaining_tokens
    );
    assert_eq!(call.session_id.as_ref(), Some(&session));
    assert_eq!(call.turn_id, None, "标题生成不属于任何轮次");
    assert!(call.single_shot, "标题生成只尝试一次");
    assert_eq!(call.max_attempts, Some(NonZeroU32::MIN));
    assert!(call.deadline > call.received_at, "截止时间必须在调用之后");
    assert!(
        call.deadline <= call.received_at + TITLE_CALL_TIMEOUT,
        "截止时间不得超过标题生成的超时"
    );
}

#[tokio::test]
async fn generated_titles_are_trimmed_unquoted_and_kept_on_one_line() {
    let log = ModelCallLog::default();
    let (title, fake, _) = generating(vec![fake_model(
        "main",
        ModelRole::Main,
        Reply::Text("  \"Fix\n  login\"  "),
        &log,
    )]);
    title
        .generate_title(
            &sid("s"),
            &conversation(&["why does login fail"]),
            &running(),
        )
        .await
        .unwrap();
    assert_eq!(stored(&fake, AI_TITLE).await, Some(json!("Fix login")));
}

#[tokio::test]
async fn generation_prefers_the_model_declared_for_the_small_role() {
    let log = ModelCallLog::default();
    let (title, _, calls) = generating(vec![
        fake_model(
            "main",
            ModelRole::Main,
            Reply::Text(r#"{"title": "main title"}"#),
            &log,
        ),
        fake_model(
            "small",
            ModelRole::Small,
            Reply::Text(r#"{"title": "small title"}"#),
            &log,
        ),
    ]);
    let generated = title
        .generate_title(
            &sid("s"),
            &conversation(&["why does login fail"]),
            &running(),
        )
        .await
        .unwrap();
    assert_eq!(generated, Some("small title".to_owned()));
    assert_eq!(recorded_calls(&calls)[0].model, "small");
}

#[tokio::test]
async fn generation_uses_a_listed_model_when_no_small_role_is_declared() {
    let log = ModelCallLog::default();
    let (title, _, calls) = generating(vec![fake_model(
        "main",
        ModelRole::Main,
        Reply::Text(r#"{"title": "main title"}"#),
        &log,
    )]);
    let generated = title
        .generate_title(
            &sid("s"),
            &conversation(&["why does login fail"]),
            &running(),
        )
        .await
        .unwrap();
    assert_eq!(generated, Some("main title".to_owned()));
    assert_eq!(recorded_calls(&calls)[0].model, "main");
}

#[tokio::test]
async fn slash_commands_become_the_title_without_a_model_call() {
    let log = ModelCallLog::default();
    let (title, fake, calls) = generating(vec![fake_model(
        "main",
        ModelRole::Main,
        Reply::Text(r#"{"title": "unused"}"#),
        &log,
    )]);
    let generated = title
        .generate_title(
            &sid("s"),
            &conversation(&["/fix the login bug now"]),
            &running(),
        )
        .await
        .unwrap();
    assert_eq!(generated, Some("fix".to_owned()));
    assert_eq!(stored(&fake, AI_TITLE).await, Some(json!("fix")));
    assert!(recorded_calls(&calls).is_empty(), "斜杠命令不得交给模型");
}

#[tokio::test]
async fn long_multi_message_descriptions_keep_the_last_thousand_characters() {
    let log = ModelCallLog::default();
    let (title, _, calls) = generating(vec![fake_model(
        "main",
        ModelRole::Main,
        Reply::Text(r#"{"title": "Fix login"}"#),
        &log,
    )]);
    title
        .generate_title(
            &sid("s"),
            &conversation(&[&"x".repeat(600), &"y".repeat(600)]),
            &running(),
        )
        .await
        .unwrap();
    assert_eq!(
        user_text(&recorded_calls(&calls)[0]),
        format!("{}\n{}", "x".repeat(399), "y".repeat(600))
    );
}

#[tokio::test]
async fn long_single_messages_keep_the_first_thousand_characters() {
    let log = ModelCallLog::default();
    let (title, _, calls) = generating(vec![fake_model(
        "main",
        ModelRole::Main,
        Reply::Text(r#"{"title": "Fix login"}"#),
        &log,
    )]);
    let message = format!("{}{}", "a".repeat(1000), "b".repeat(200));
    title
        .generate_title(&sid("s"), &conversation(&[&message]), &running())
        .await
        .unwrap();
    assert_eq!(
        user_text(&recorded_calls(&calls)[0]),
        "a".repeat(1000),
        "单条消息应保留开头"
    );
}

#[tokio::test]
async fn short_descriptions_are_sent_unchanged() {
    let log = ModelCallLog::default();
    let (title, _, calls) = generating(vec![fake_model(
        "main",
        ModelRole::Main,
        Reply::Text(r#"{"title": "Fix login"}"#),
        &log,
    )]);
    title
        .generate_title(&sid("s"), &conversation(&["first", "second"]), &running())
        .await
        .unwrap();
    assert_eq!(user_text(&recorded_calls(&calls)[0]), "first\nsecond");
}

#[tokio::test]
async fn model_failures_leave_no_ai_title() {
    let log = ModelCallLog::default();
    let (title, fake, calls) =
        generating(vec![fake_model("main", ModelRole::Main, Reply::Fail, &log)]);
    assert_eq!(
        title
            .generate_title(
                &sid("s"),
                &conversation(&["why does login fail"]),
                &running()
            )
            .await
            .unwrap(),
        None
    );
    assert_eq!(recorded_calls(&calls).len(), 1, "失败不重试");
    assert_eq!(stored(&fake, AI_TITLE).await, None);
}

#[tokio::test]
async fn a_model_call_that_never_answers_gives_up_at_the_deadline() {
    let log = ModelCallLog::default();
    let (mut title, fake, _) =
        generating(vec![fake_model("main", ModelRole::Main, Reply::Hang, &log)]);
    title.call_timeout = Duration::from_millis(30);
    let started = Instant::now();
    let generated = title
        .generate_title(
            &sid("s"),
            &conversation(&["why does login fail"]),
            &running(),
        )
        .await
        .unwrap();
    assert_eq!(generated, None);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(stored(&fake, AI_TITLE).await, None);
}

#[tokio::test]
async fn blank_replies_are_not_persisted() {
    let log = ModelCallLog::default();
    let (title, fake, _) = generating(vec![fake_model(
        "main",
        ModelRole::Main,
        Reply::Text("   "),
        &log,
    )]);
    assert_eq!(
        title
            .generate_title(
                &sid("s"),
                &conversation(&["why does login fail"]),
                &running()
            )
            .await
            .unwrap(),
        None
    );
    assert_eq!(stored(&fake, AI_TITLE).await, None);
}

#[tokio::test]
async fn quote_only_replies_are_not_persisted() {
    let log = ModelCallLog::default();
    let (title, fake, _) = generating(vec![fake_model(
        "main",
        ModelRole::Main,
        Reply::Text("\"\""),
        &log,
    )]);
    assert_eq!(
        title
            .generate_title(
                &sid("s"),
                &conversation(&["why does login fail"]),
                &running()
            )
            .await
            .unwrap(),
        None
    );
    assert_eq!(stored(&fake, AI_TITLE).await, None);
}

#[tokio::test]
async fn tool_call_replies_are_not_titles() {
    let log = ModelCallLog::default();
    let (title, fake, _) = generating(vec![fake_model("main", ModelRole::Main, Reply::Tool, &log)]);
    assert_eq!(
        title
            .generate_title(
                &sid("s"),
                &conversation(&["why does login fail"]),
                &running()
            )
            .await
            .unwrap(),
        None
    );
    assert_eq!(stored(&fake, AI_TITLE).await, None);
}

#[tokio::test]
async fn generation_is_skipped_when_the_user_already_named_the_session() {
    let log = ModelCallLog::default();
    let (title, fake, calls) = generating(vec![fake_model(
        "main",
        ModelRole::Main,
        Reply::Text(r#"{"title": "unused"}"#),
        &log,
    )]);
    let session = sid("s");
    title
        .save_custom_title(&session, "user title", TitleSource::User, None)
        .await
        .unwrap();
    assert_eq!(
        title
            .generate_title(&session, &conversation(&["/fix the login bug"]), &running())
            .await
            .unwrap(),
        None
    );
    assert!(
        recorded_calls(&calls).is_empty(),
        "已有用户命名时不得调用模型"
    );
    assert_eq!(stored(&fake, AI_TITLE).await, None);
}

#[tokio::test]
async fn generation_is_skipped_when_an_ai_title_already_exists() {
    let log = ModelCallLog::default();
    let (title, fake, calls) = generating(vec![fake_model(
        "main",
        ModelRole::Main,
        Reply::Text(r#"{"title": "second"}"#),
        &log,
    )]);
    let session = sid("s");
    assert_eq!(
        title
            .generate_title(&session, &conversation(&["first question"]), &running())
            .await
            .unwrap(),
        Some("second".to_owned())
    );
    assert_eq!(
        title
            .generate_title(&session, &conversation(&["another question"]), &running())
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        recorded_calls(&calls).len(),
        1,
        "已有 AI 标题时不得再次调用模型"
    );
    assert_eq!(stored(&fake, AI_TITLE).await, Some(json!("second")));
}

#[tokio::test]
async fn generation_needs_a_model_catalog() {
    let (meta, fake) = meta_service();
    let session = sid("s");

    let without_catalog = SessionMetaTitle::new(meta.clone());
    let empty = empty_catalog(model_ref("missing"));
    for title in [
        without_catalog,
        SessionMetaTitle::with_catalog(meta, Arc::new(empty))
            .with_model_selector(Arc::new(fixed_selector(model_ref("missing")))),
    ] {
        assert_eq!(
            title
                .generate_title(
                    &session,
                    &conversation(&["why does login fail"]),
                    &running()
                )
                .await
                .unwrap(),
            None
        );
    }
    assert_eq!(stored(&fake, AI_TITLE).await, None);
}

#[tokio::test]
async fn a_session_without_conversation_text_generates_nothing() {
    let log = ModelCallLog::default();
    let (title, fake, calls) = generating(vec![fake_model(
        "main",
        ModelRole::Main,
        Reply::Text(r#"{"title": "unused"}"#),
        &log,
    )]);
    for view in [
        Vec::new(),
        vec![message(
            "sys",
            Message::System,
            vec![MessageBlock::Text {
                text: "system prompt".into(),
            }],
        )],
        vec![user_message("u1", "   ")],
    ] {
        let claim = title
            .try_begin_generation(&sid("s"))
            .expect("每次生成结束后凭证都应已释放");
        title
            .on_turn_started(&sid("s"), &view, &running(), claim)
            .await;
    }
    assert!(recorded_calls(&calls).is_empty());
    assert_eq!(stored(&fake, AI_TITLE).await, None);
}

// ─── 描述抽取（AR-ST-01） ─────────────────────────────────────────────────────

#[test]
fn conversation_text_keeps_user_and_assistant_text_only() {
    let messages = vec![
        message(
            "sys",
            Message::System,
            vec![MessageBlock::Text {
                text: "system prompt".into(),
            }],
        ),
        user_message("u1", "fix login"),
        message(
            "a1",
            Message::Assistant,
            vec![
                MessageBlock::Thinking {
                    thinking: "plan".into(),
                },
                MessageBlock::Text {
                    text: "Looking into it".into(),
                },
                MessageBlock::ToolUse {
                    id: ToolCallId::new("toolu_1"),
                    name: "Bash".into(),
                    input: json!({"command": "ls"}),
                },
            ],
        ),
        message(
            "t1",
            Message::Tool,
            vec![MessageBlock::ToolResult {
                tool_use_id: ToolCallId::new("toolu_1"),
                content: json!({"ok": true}),
                is_error: false,
            }],
        ),
        text_attachment("file", "attached"),
        hook_result_message("hook", "hook said"),
        command_message(
            "c1",
            vec![MessageBlock::Text {
                text: "/run tests".into(),
            }],
        ),
        message(
            "a2",
            Message::Assistant,
            vec![MessageBlock::Image { value: Value::Null }],
        ),
    ];

    let conversation = ConversationText::from_messages(&messages).expect("消息视图里有对话文本");

    assert_eq!(
        conversation.texts(),
        ["fix login", "Looking into it", "/run tests"],
        "只取用户与助手的对话、命令消息里的文本块"
    );
}

// ─── 三个标题字段的存储 ───────────────────────────────────────────────────────

#[tokio::test]
async fn first_prompt_is_stored_once_as_its_own_field() {
    let (title, fake) = harness();
    let session = sid("s");
    let view = vec![user_message("u1", "why does login fail")];

    let claim = title
        .try_begin_generation(&session)
        .expect("空闲会话应能领取凭证");
    title
        .on_turn_started(&session, &view, &running(), claim)
        .await;

    assert_eq!(
        stored(&fake, FIRST_PROMPT).await,
        Some(json!("why does login fail")),
        "首条用户提示单独存进 first_prompt"
    );
    assert_eq!(
        stored(&fake, AI_TITLE).await,
        None,
        "没有模型目录时不写 ai_title"
    );
    assert_eq!(stored(&fake, CUSTOM_TITLE).await, None, "不写 custom_title");

    // 后续轮次不覆盖已经落盘的首条 prompt。
    let later = vec![
        user_message("u1", "why does login fail"),
        user_message("u2", "and then what"),
    ];
    let claim = title
        .try_begin_generation(&session)
        .expect("上一次生成结束后应能再领取");
    title
        .on_turn_started(&session, &later, &running(), claim)
        .await;
    assert_eq!(
        stored(&fake, FIRST_PROMPT).await,
        Some(json!("why does login fail")),
        "first_prompt 只写一次"
    );
}

#[tokio::test]
async fn ai_custom_and_first_prompt_keep_distinct_storage() {
    let log = ModelCallLog::default();
    let (title, fake, _) = generating(vec![fake_model(
        "main",
        ModelRole::Main,
        Reply::Text(r#"{"title": "Fix login"}"#),
        &log,
    )]);
    let session = sid("s");
    let view = vec![user_message("u1", "why does login fail")];
    let claim = title
        .try_begin_generation(&session)
        .expect("空闲会话应能领取凭证");
    title
        .on_turn_started(&session, &view, &running(), claim)
        .await;

    assert_eq!(
        stored(&fake, FIRST_PROMPT).await,
        Some(json!("why does login fail"))
    );
    assert_eq!(stored(&fake, AI_TITLE).await, Some(json!("Fix login")));

    title
        .save_custom_title(&session, "Renamed by user", TitleSource::User, None)
        .await
        .unwrap();

    assert_eq!(
        stored(&fake, CUSTOM_TITLE).await,
        Some(json!("Renamed by user"))
    );
    assert_eq!(
        stored(&fake, AI_TITLE).await,
        Some(json!("Fix login")),
        "用户命名不覆盖 ai_title"
    );
    assert_eq!(
        stored(&fake, FIRST_PROMPT).await,
        Some(json!("why does login fail")),
        "用户命名不覆盖 first_prompt"
    );
    assert_eq!(
        title.title(&session).await.unwrap(),
        Some("Renamed by user".into()),
        "显示链优先取用户命名"
    );
}

// ─── 生成单飞 ─────────────────────────────────────────────────────────────────

#[test]
fn a_session_runs_at_most_one_generation_at_a_time() {
    let (title, _) = harness();
    let session = sid("s");
    let claim = title
        .try_begin_generation(&session)
        .expect("空闲会话应能领取凭证");
    assert!(
        title.try_begin_generation(&session).is_none(),
        "已有生成在途时不得再领取"
    );
    assert!(
        title.try_begin_generation(&sid("other")).is_some(),
        "其他会话不受影响"
    );

    drop(claim);
    assert!(
        title.try_begin_generation(&session).is_some(),
        "凭证释放后应能再次领取"
    );
}

#[test]
fn generations_are_deduplicated_across_clones_of_the_facade() {
    let (title, _) = harness();
    let clone = title.clone();
    let claim = clone.try_begin_generation(&sid("s")).expect("首次领取");
    assert!(
        title.try_begin_generation(&sid("s")).is_none(),
        "克隆之间共享同一份在途集合"
    );
    drop(claim);
    assert!(title.try_begin_generation(&sid("s")).is_some());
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

// ─── 取消与竞态 ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_turn_cancelled_beforehand_never_calls_the_model() {
    let log = ModelCallLog::default();
    let (title, fake, calls) = generating(vec![fake_model(
        "small",
        ModelRole::Small,
        Reply::Text(r#"{"title": "unused"}"#),
        &log,
    )]);
    let signal = CancellationToken::new();
    signal.cancel();

    assert_eq!(
        title
            .generate_title(&sid("s"), &conversation(&["why does login fail"]), &signal)
            .await
            .unwrap(),
        None
    );
    assert!(
        recorded_calls(&calls).is_empty(),
        "已取消的轮次不得调用模型"
    );
    assert_eq!(stored(&fake, AI_TITLE).await, None);
}

#[tokio::test]
async fn a_cancelled_turn_aborts_the_model_call() {
    let log = ModelCallLog::default();
    let (title, fake, calls) = generating(vec![fake_model(
        "small",
        ModelRole::Small,
        Reply::Hang,
        &log,
    )]);
    let signal = CancellationToken::new();
    let session = sid("s");
    let generation = {
        let title = title.clone();
        let signal = signal.clone();
        tokio::spawn(async move {
            title
                .generate_title(&session, &conversation(&["why does login fail"]), &signal)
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

    let generated = tokio::time::timeout(Duration::from_secs(2), generation)
        .await
        .expect("取消后应立即返回")
        .unwrap()
        .unwrap();

    assert_eq!(generated, None);
    assert!(
        cancelled_at.elapsed() < Duration::from_secs(1),
        "取消应中止模型调用，而不是等超时"
    );
    assert_eq!(stored(&fake, AI_TITLE).await, None);
}

/// 用户在模型生成期间命名会话：候选不得覆盖用户命名（门控④的竞态形态，AR-ST-04）。
#[tokio::test]
async fn a_rename_during_generation_is_never_overwritten() {
    let log = ModelCallLog::default();
    let (title, fake, calls) = generating(vec![fake_model(
        "small",
        ModelRole::Small,
        Reply::After(Duration::from_millis(200), "Generated name"),
        &log,
    )]);
    let session = sid("s");
    let generation = {
        let title = title.clone();
        let session = session.clone();
        tokio::spawn(async move {
            title
                .generate_title(
                    &session,
                    &conversation(&["why does login fail"]),
                    &running(),
                )
                .await
        })
    };
    assert_eq!(
        calls_settled_at(&calls, 1).await,
        1,
        "生成应已进行到模型调用"
    );
    title
        .save_custom_title(&session, "Chosen by user", TitleSource::User, None)
        .await
        .unwrap();

    assert_eq!(
        generation.await.unwrap().unwrap(),
        None,
        "生成期间用户已命名，候选不得固化"
    );
    assert_eq!(stored(&fake, AI_TITLE).await, None);
    assert_eq!(
        title.title(&session).await.unwrap(),
        Some("Chosen by user".into())
    );
}

#[test]
fn pre_write_gates_run_in_the_design_order() {
    assert_eq!(
        GenerationGate::PRE_WRITE,
        [
            GenerationGate::CustomTitlePresent,
            GenerationGate::AiTitlePresent
        ]
    );
}

// ─── 思考控制与失败退避 ───────────────────────────────────────────────────────

#[tokio::test]
async fn title_generation_asks_the_model_not_to_think() {
    let log = ModelCallLog::default();
    let (title, _, calls) = generating(vec![fake_model(
        "small",
        ModelRole::Small,
        Reply::Text(r#"{"title": "Fix login"}"#),
        &log,
    )]);

    title
        .generate_title(
            &sid("s"),
            &conversation(&["why does login fail"]),
            &running(),
        )
        .await
        .unwrap();

    assert_eq!(
        recorded_calls(&calls)[0].thinking,
        Some(false),
        "标题调用要求模型关闭思考"
    );
}

#[tokio::test]
async fn a_rejected_thinking_control_falls_back_to_low_effort() {
    // 有的模型不能关闭思考，网关以 Validation 拒绝；这时改用最低推理强度重发。
    let log = ModelCallLog::default();
    let (title, _, calls) = generating(vec![fake_model(
        "small",
        ModelRole::Small,
        Reply::Reject {
            times: 1_u32,
            category: ErrorCategory::Validation,
            then: "Fix login",
        },
        &log,
    )]);

    assert_eq!(
        title
            .generate_title(
                &sid("s"),
                &conversation(&["why does login fail"]),
                &running()
            )
            .await
            .unwrap(),
        Some("Fix login".to_owned())
    );
    let calls = recorded_calls(&calls);
    assert_eq!(calls.len(), 2, "第一种控制被拒绝后应换一种重发");
    assert_eq!(calls[0].thinking, Some(false));
    assert_eq!(calls[1].thinking, None, "第二种控制不再要求关闭思考");
    assert_eq!(calls[1].reasoning_effort.as_deref(), Some("low"));
}

#[tokio::test]
async fn every_rejected_thinking_control_falls_back_to_the_model_defaults() {
    let log = ModelCallLog::default();
    let (title, _, calls) = generating(vec![fake_model(
        "small",
        ModelRole::Small,
        Reply::Reject {
            times: 2_u32,
            category: ErrorCategory::Validation,
            then: "Fix login",
        },
        &log,
    )]);

    assert_eq!(
        title
            .generate_title(
                &sid("s"),
                &conversation(&["why does login fail"]),
                &running()
            )
            .await
            .unwrap(),
        Some("Fix login".to_owned())
    );
    let calls = recorded_calls(&calls);
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[2].thinking, None);
    assert_eq!(calls[2].reasoning_effort, None);
}

#[tokio::test]
async fn other_model_failures_are_not_retried_with_another_thinking_control() {
    let log = ModelCallLog::default();
    let (title, fake, calls) = generating(vec![fake_model(
        "small",
        ModelRole::Small,
        Reply::Fail,
        &log,
    )]);

    assert_eq!(
        title
            .generate_title(
                &sid("s"),
                &conversation(&["why does login fail"]),
                &running()
            )
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        recorded_calls(&calls).len(),
        1,
        "不可用等其他失败不换思考控制重试"
    );
    assert_eq!(stored(&fake, AI_TITLE).await, None);
}

#[tokio::test]
async fn a_failed_generation_backs_off_until_the_retry_window_passes() {
    let log = ModelCallLog::default();
    let (mut title, fake, calls) = generating(vec![fake_model(
        "small",
        ModelRole::Small,
        Reply::Reject {
            times: 1_u32,
            category: ErrorCategory::Unavailable,
            then: "Fix login",
        },
        &log,
    )]);
    title.retry_backoff = Duration::from_millis(120);
    let session = sid("s");

    assert_eq!(
        title
            .generate_title(
                &session,
                &conversation(&["why does login fail"]),
                &running()
            )
            .await
            .unwrap(),
        None
    );
    assert_eq!(recorded_calls(&calls).len(), 1);

    assert_eq!(
        title
            .generate_title(
                &session,
                &conversation(&["why does login fail"]),
                &running()
            )
            .await
            .unwrap(),
        None
    );
    assert_eq!(recorded_calls(&calls).len(), 1, "退避期内不得再调用模型");
    assert_eq!(stored(&fake, AI_TITLE).await, None);

    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        title
            .generate_title(
                &session,
                &conversation(&["why does login fail"]),
                &running()
            )
            .await
            .unwrap(),
        Some("Fix login".to_owned()),
        "退避结束后应重新尝试"
    );
    assert_eq!(recorded_calls(&calls).len(), 2);
}

#[tokio::test]
async fn the_retry_backoff_only_applies_to_the_session_that_failed() {
    let log = ModelCallLog::default();
    let (mut title, _, _) = generating(vec![fake_model(
        "small",
        ModelRole::Small,
        Reply::Reject {
            times: 1_u32,
            category: ErrorCategory::Unavailable,
            then: "Fix login",
        },
        &log,
    )]);
    title.retry_backoff = Duration::from_secs(60);

    title
        .generate_title(
            &sid("failed"),
            &conversation(&["why does login fail"]),
            &running(),
        )
        .await
        .unwrap();
    assert_eq!(
        title
            .generate_title(
                &sid("other"),
                &conversation(&["why does login fail"]),
                &running()
            )
            .await
            .unwrap(),
        Some("Fix login".to_owned()),
        "别的会话不受这一次失败退避影响"
    );
}

#[test]
fn forget_session_clears_retry_backoff() {
    let (title, _) = harness();
    let session = sid("s");
    title.defer_retry(&session);
    assert!(title.in_retry_backoff(&session));

    title.forget_session(&session);

    assert!(!title.in_retry_backoff(&session));
}

// ─── 候选格式关 ───────────────────────────────────────────────────────────────

#[test]
fn blank_overlong_markup_and_echoed_replies_are_not_titles() {
    assert_eq!(title_candidate("   ", "why does login fail"), Err("empty"));
    assert_eq!(
        title_candidate(
            &"长".repeat(TITLE_CANDIDATE_MAX_CHARS + 1),
            "why does login fail"
        ),
        Err("too_long")
    );
    assert_eq!(
        title_candidate("**Fix login**", "why does login fail"),
        Err("markup")
    );
    assert_eq!(
        title_candidate(" 探索 一下 ", "探索一下"),
        Err("echo"),
        "照抄对话描述本身的回复不是标题"
    );
    assert_eq!(
        title_candidate(" \"Fix\n login\" ", "why does login fail"),
        Ok("Fix login".to_owned())
    );
}

#[test]
fn json_replies_are_unwrapped_and_plain_replies_still_work() {
    assert_eq!(
        title_text(r#"{"title": "Fix login"}"#),
        Ok("Fix login".to_owned())
    );
    assert_eq!(
        title_text("```json\n{\"title\": \"Fix login\"}\n```"),
        Ok("Fix login".to_owned()),
        "带代码围栏的 JSON 也要能解出来"
    );
    assert_eq!(title_text(r#"{"title": 3}"#), Err("title_not_a_string"));
    assert_eq!(title_text(r#"{"name": "x"}"#), Err("missing_title"));
    assert_eq!(title_text(r#"{"title": "broken"#), Err("invalid_json"));
    assert_eq!(
        title_text("Fix login"),
        Ok("Fix login".to_owned()),
        "模型没按 JSON 输出时按裸文本处理，仍交给格式关"
    );
}

#[tokio::test]
async fn an_invalid_json_reply_is_retried_with_a_stricter_request() {
    let log = ModelCallLog::default();
    let (title, _, calls) = generating(vec![fake_model(
        "small",
        ModelRole::Small,
        // 第一次是坏 JSON，第二次按格式给出标题。
        Reply::Then(r#"{"title": "探索"#, r#"{"title": "探索性话题讨论"}"#),
        &log,
    )]);
    assert_eq!(
        title
            .generate_title(&sid("s"), &conversation(&["探索一下"]), &running())
            .await
            .unwrap(),
        Some("探索性话题讨论".to_owned())
    );
    assert_eq!(
        recorded_calls(&calls).len(),
        2,
        "坏 JSON 应触发一次更严格的请求"
    );
}

#[tokio::test]
async fn the_preferred_language_is_injected_into_the_prompt() {
    let log = ModelCallLog::default();
    let (title, fake, calls) = generating(vec![fake_model(
        "small",
        ModelRole::Small,
        Reply::Text(r#"{"title": "Investigate title generation"}"#),
        &log,
    )])
    .language(Some(Language("English".to_owned())));

    assert_eq!(
        title
            .generate_title(&sid("s"), &conversation(&["标题为什么不对"]), &running())
            .await
            .unwrap(),
        Some("Investigate title generation".to_owned())
    );
    let system = match &recorded_calls(&calls)[0].messages[0] {
        KernelMessage::System(text) => text.clone(),
        other => panic!("请求应以系统提示开头，实际：{other:?}"),
    };
    assert!(
        system.contains("Write the title in English."),
        "偏好语言应注入提示词，实际：{system}"
    );
    assert_eq!(
        stored(&fake, AI_TITLE).await,
        Some(json!("Investigate title generation"))
    );
}

#[tokio::test]
async fn an_echoed_user_text_is_retried_with_a_stricter_request() {
    let log = ModelCallLog::default();
    let (title, fake, calls) = generating(vec![fake_model(
        "small",
        ModelRole::Small,
        // 第一次照抄用户消息，第二次给出真正的标题。
        Reply::Then(r#"{"title": "探索一下"}"#, r#"{"title": "探索性话题讨论"}"#),
        &log,
    )]);
    let session = sid("s");
    assert_eq!(
        title
            .generate_title(&session, &conversation(&["探索一下"]), &running())
            .await
            .unwrap(),
        Some("探索性话题讨论".to_owned())
    );
    let recorded = recorded_calls(&calls);
    assert_eq!(recorded.len(), 2, "照抄的候选应触发一次更严格的请求");
    assert_eq!(user_text(&recorded[0]), "探索一下");
    assert!(
        user_text(&recorded[1]).starts_with("探索一下")
            && user_text(&recorded[1]).contains("JSON object"),
        "第二次请求应带上格式约束，实际：{}",
        user_text(&recorded[1])
    );
    assert_eq!(stored(&fake, AI_TITLE).await, Some(json!("探索性话题讨论")));
}

#[tokio::test]
async fn a_reply_that_keeps_failing_the_format_gate_is_not_persisted() {
    let log = ModelCallLog::default();
    let (mut title, fake, calls) = generating(vec![fake_model(
        "small",
        ModelRole::Small,
        // 两个候选都不合格：带 markdown 的解释，不是标题。
        Reply::Text("**说明：** 用户只是想随便看看，没有具体目标。"),
        &log,
    )]);
    title.retry_backoff = Duration::from_millis(120);
    let session = sid("s");

    assert_eq!(
        title
            .generate_title(&session, &conversation(&["探索一下"]), &running())
            .await
            .unwrap(),
        None
    );
    assert_eq!(recorded_calls(&calls).len(), 2, "不合格时只补一次请求");
    assert_eq!(stored(&fake, AI_TITLE).await, None, "不合格的候选不得落盘");

    assert_eq!(
        title
            .generate_title(&session, &conversation(&["探索一下"]), &running())
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        recorded_calls(&calls).len(),
        2,
        "候选不合格同样进入失败退避，退避期内不再重发"
    );
}
