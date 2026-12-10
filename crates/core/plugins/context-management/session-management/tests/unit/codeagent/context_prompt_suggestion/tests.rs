//! `context-prompt-suggestion` 的单元测试：门控全集、13 项质量过滤、两层开关与旁路模型调用。
//!
//! 会话用内存版 `SessionService`（`support::FakeSession`）提供消息视图，模型用真实
//! `LlmRuntime` 加假 `ModelAdapter`（`support::fake_model`）：门控命中时断言**没有**发起模型
//! 调用，生成路径从录下的请求断言选模、上下文、单次调用上下文与预算。
//!
//! 配置层与权限模式查询用本文件内的假实现注入，不依赖真实配置/权限插件。环境开关用例持
//! `support::env_lock` 串行；其余用例用显式 `SuggestionConfig::enabled()` 构造门面，不受进程
//! 环境影响。

use context_management_contracts::session::MessageExt;
use std::num::NonZeroU32;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use context_management_contracts::BoxFuture;
use context_management_contracts::CancellationToken;
use context_management_contracts::context::context_prompt_suggestion::{
    PromptSuggestion, SuggestionError,
};
use context_management_contracts::context::context_token_meter::NormalizedTokenUsage;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{Message, MessageBlock};
use core_contracts::{KernelMessage, ModelRole, SessionId};
use permission_contracts::{
    QuerySessionPermissionMode, SessionModeQueryError, SessionPermissionModeQueryService,
};

use super::*;
use crate::codeagent::context_prompt_suggestion::config::{
    ENABLE_PROMPT_SUGGESTION_ENV, SuggestionConfig,
};
use crate::codeagent::context_prompt_suggestion::filter::{
    FilterReason, MAX_SUGGESTION_CHARS, MAX_SUGGESTION_WORDS, should_filter_suggestion,
};
use crate::codeagent::context_prompt_suggestion::settings::PromptSuggestionSettingsSource;
use crate::support::env_lock::env_lock;
use crate::support::fake_model::{
    ModelCallLog, Reply, empty_catalog, fake_catalog, fake_model, recorded_calls,
};
use crate::support::{
    FakeSession, assistant_message, command_message, message, model_ref, user_message,
};

/// 测试会话 ID。
const SESSION: &str = "session-suggestion";

fn sid(name: &str) -> SessionId {
    SessionId::from(name)
}

/// 一次通过的对话：两条 assistant 响应、无 API 错误、用量不足 cache_cold。
fn passing_conversation() -> Vec<Message> {
    vec![
        user_message("u1", "why does login fail"),
        assistant_message("a1", "Because the token expired."),
        user_message("u2", "fix it"),
        assistant_message("a2", "Fixed the token refresh."),
    ]
}

/// 归一 token 用量。
fn usage(input: u64, cache_creation: u64, output: u64) -> NormalizedTokenUsage {
    NormalizedTokenUsage {
        input_tokens: input,
        cache_creation_input_tokens: cache_creation,
        output_tokens: output,
        cache_read_input_tokens: 0,
    }
}

fn with_usage(mut message: Message, usage: NormalizedTokenUsage) -> Message {
    message.conversation_mut().unwrap().usage = Some(usage);
    message
}

fn with_api_error(mut message: Message) -> Message {
    message.conversation_mut().unwrap().is_api_error = true;
    message
}

/// 固定取值的配置层读取器：`None` 表示读不出来（回退默认启用）。
struct FixedSettings(Option<bool>);

impl PromptSuggestionSettingsSource for FixedSettings {
    fn prompt_suggestion_enabled<'a>(&'a self, _cwd: &'a Path) -> BoxFuture<'a, Option<bool>> {
        let value = self.0;
        Box::pin(async move { value })
    }
}

/// 固定结论的权限模式查询：`Ok` 为当前模式 ID，`Err` 为读不出来。
struct FixedMode(Result<&'static str, SessionModeQueryError>);

impl QuerySessionPermissionMode for FixedMode {
    fn get_session_permission_mode<'a>(
        &'a self,
        _session_id: String,
    ) -> permission_contracts::BoxFuture<'a, Result<String, SessionModeQueryError>> {
        let value = self.0.clone();
        Box::pin(async move { value.map(str::to_owned) })
    }
}

/// 一次测试装配：业务门面、模型调用记录与会话假件。
struct Harness {
    suggestion: ContextPromptSuggestion,
    calls: ModelCallLog,
    fake: FakeSession,
}

impl Harness {
    async fn run(&self) -> Result<PromptSuggestion, SuggestionError> {
        self.suggestion.suggest_next(&sid(SESSION), None).await
    }

    /// 带取消令牌运行：入口预检与生成后检查都看这个令牌。
    async fn run_with(
        &self,
        signal: CancellationToken,
    ) -> Result<PromptSuggestion, SuggestionError> {
        self.suggestion
            .suggest_next(&sid(SESSION), Some(signal))
            .await
    }

    /// 断言被抑制并返回原因码。
    async fn reason(&self) -> String {
        self.run()
            .await
            .expect_err("suggestion should be suppressed")
            .0
    }

    /// 注入配置层读取器。
    fn with_settings(mut self, enabled: Option<bool>) -> Self {
        self.suggestion = self
            .suggestion
            .clone()
            .with_settings(Arc::new(FixedSettings(enabled)));
        self
    }

    /// 注入权限模式查询服务。
    fn with_mode(mut self, mode: Result<&'static str, SessionModeQueryError>) -> Self {
        self.suggestion = self.suggestion.clone().with_permission_mode_query(Arc::new(
            SessionPermissionModeQueryService::new(Arc::new(FixedMode(mode))),
        ));
        self
    }
}

/// 按给定消息、模型回复与开关装配门面；`register` 为假时消息视图读取失败。
fn harness_with(
    messages: Vec<Message>,
    reply: Reply,
    register: bool,
    config: SuggestionConfig,
) -> Harness {
    let fake = FakeSession::new();
    if register {
        fake.register(&sid(SESSION));
    }
    fake.set_messages(messages);
    let session = Arc::new(SessionService {
        api: Box::new(fake.clone()),
    });
    let calls = ModelCallLog::default();
    let catalog = Arc::new(fake_catalog(&[fake_model(
        "main",
        ModelRole::Main,
        reply,
        &calls,
    )]));
    let suggestion = ContextPromptSuggestion::new(session, catalog).with_config(config);
    Harness {
        suggestion,
        calls,
        fake,
    }
}

/// 用通过的对话装配门面。
fn harness(reply: Reply) -> Harness {
    harness_with(
        passing_conversation(),
        reply,
        true,
        SuggestionConfig::enabled(),
    )
}

// ─── 三重门控（AR-PSG-01） ────────────────────────────────────────────────────

#[tokio::test]
async fn early_conversation_is_suppressed_without_calling_the_model() {
    let messages = vec![
        user_message("u1", "why does login fail"),
        assistant_message("a1", "Because the token expired."),
    ];
    let harness = harness_with(
        messages,
        Reply::Text("unused"),
        true,
        SuggestionConfig::enabled(),
    );
    assert_eq!(harness.reason().await, REASON_EARLY_CONVERSATION);
    assert!(
        recorded_calls(&harness.calls).is_empty(),
        "轮次不足时不得调用模型"
    );
}

#[tokio::test]
async fn assistant_responses_are_counted_by_response_id_and_skip_api_errors() {
    // 同一 API 响应的多条消息记录只算一轮。
    let duplicated = vec![
        user_message("u1", "why"),
        assistant_message("a1", "first record"),
        assistant_message("a1", "second record"),
    ];
    assert_eq!(count_llm_turns(&duplicated), 1);

    // API 错误消息不计入轮次。
    let with_error = vec![
        user_message("u1", "why"),
        assistant_message("a1", "ok"),
        with_api_error(assistant_message("a2", "boom")),
    ];
    assert_eq!(count_llm_turns(&with_error), 1);

    let harness = harness_with(
        with_error,
        Reply::Text("unused"),
        true,
        SuggestionConfig::enabled(),
    );
    assert_eq!(harness.reason().await, REASON_EARLY_CONVERSATION);
    assert!(recorded_calls(&harness.calls).is_empty());
}

#[tokio::test]
async fn a_failed_last_response_is_suppressed_without_calling_the_model() {
    let messages = vec![
        user_message("u1", "why"),
        assistant_message("a1", "first answer"),
        user_message("u2", "and then"),
        assistant_message("a2", "second answer"),
        with_api_error(assistant_message("a3", "upstream error")),
    ];
    let harness = harness_with(
        messages,
        Reply::Text("unused"),
        true,
        SuggestionConfig::enabled(),
    );
    assert_eq!(harness.reason().await, REASON_LAST_RESPONSE_ERROR);
    assert!(
        recorded_calls(&harness.calls).is_empty(),
        "末条是 API 错误时不得调用模型"
    );
}

#[tokio::test]
async fn a_cold_cache_is_suppressed_without_calling_the_model() {
    let messages = vec![
        user_message("u1", "why"),
        assistant_message("a1", "first answer"),
        user_message("u2", "and then"),
        with_usage(
            assistant_message("a2", "second answer"),
            usage(5_000, 3_000, 2_001),
        ),
    ];
    let harness = harness_with(
        messages,
        Reply::Text("unused"),
        true,
        SuggestionConfig::enabled(),
    );
    assert_eq!(harness.reason().await, REASON_CACHE_COLD);
    assert!(
        recorded_calls(&harness.calls).is_empty(),
        "cache_cold 时不得调用模型"
    );
}

#[test]
fn cache_is_cold_only_above_the_documented_token_budget() {
    let with_tokens =
        |usage: NormalizedTokenUsage| vec![with_usage(assistant_message("a1", "answer"), usage)];
    assert!(!cache_cold(&with_tokens(usage(10_000, 0, 0))));
    assert!(cache_cold(&with_tokens(usage(10_001, 0, 0))));
    // cache_read 不计入 cache_cold 口径。
    let mut read_heavy = usage(0, 0, 0);
    read_heavy.cache_read_input_tokens = 50_000;
    assert!(!cache_cold(&with_tokens(read_heavy)));
}

// ─── 计划模式门控（AR-PSG-01 的 plan_mode） ──────────────────────────────────

#[tokio::test]
async fn plan_mode_is_suppressed_without_calling_the_model() {
    let harness = harness(Reply::Text("unused")).with_mode(Ok("plan"));
    assert_eq!(harness.reason().await, REASON_PLAN_MODE);
    assert!(
        recorded_calls(&harness.calls).is_empty(),
        "计划模式下不得调用模型"
    );
}

#[tokio::test]
async fn other_permission_modes_do_not_suppress() {
    let harness = harness(Reply::Text("Run the tests again")).with_mode(Ok("acceptEdits"));
    let suggestion = harness.run().await.expect("非计划模式应继续生成");
    assert_eq!(suggestion.text, "Run the tests again");
}

#[tokio::test]
async fn an_unreadable_permission_mode_lets_the_suggestion_through() {
    // 门控读不出状态时宁可放行：记 warn，不抑制。
    let harness = harness(Reply::Text("Run the tests again")).with_mode(Err(
        SessionModeQueryError::Unavailable("mode store is down".to_owned()),
    ));
    let suggestion = harness.run().await.expect("读不出权限模式时按放行处理");
    assert_eq!(suggestion.text, "Run the tests again");
    assert_eq!(recorded_calls(&harness.calls).len(), 1);
}

// ─── 两层开关（AR-PSG-04） ───────────────────────────────────────────────────

#[tokio::test]
async fn a_disabled_config_layer_suppresses_without_calling_the_model() {
    let harness = harness(Reply::Text("unused")).with_settings(Some(false));
    assert_eq!(harness.reason().await, REASON_DISABLED);
    assert!(
        recorded_calls(&harness.calls).is_empty(),
        "配置层关闭时不得调用模型"
    );
}

#[tokio::test]
async fn a_missing_config_layer_falls_back_to_enabled() {
    let harness = harness(Reply::Text("Run the tests again")).with_settings(None);
    let suggestion = harness.run().await.expect("配置读不出来时按默认启用处理");
    assert_eq!(suggestion.text, "Run the tests again");
    assert_eq!(recorded_calls(&harness.calls).len(), 1);
}

#[tokio::test]
async fn an_enabled_config_layer_keeps_the_suggestion() {
    let harness = harness(Reply::Text("Run the tests again")).with_settings(Some(true));
    assert!(harness.run().await.is_ok());
}

#[tokio::test]
async fn the_env_and_config_layers_are_and_ed() {
    let _guard = env_lock();
    // env 关闭 + 配置启用：仍然关闭。
    {
        let _env = EnvGuard::set(ENABLE_PROMPT_SUGGESTION_ENV, "0");
        let harness = harness_with(
            passing_conversation(),
            Reply::Text("unused"),
            true,
            SuggestionConfig::from_env(),
        )
        .with_settings(Some(true));
        assert_eq!(harness.reason().await, REASON_DISABLED);
        assert!(recorded_calls(&harness.calls).is_empty());
    }
    // env 启用 + 配置关闭：仍然关闭。
    {
        let _env = EnvGuard::set(ENABLE_PROMPT_SUGGESTION_ENV, "1");
        let harness = harness_with(
            passing_conversation(),
            Reply::Text("unused"),
            true,
            SuggestionConfig::from_env(),
        )
        .with_settings(Some(false));
        assert_eq!(harness.reason().await, REASON_DISABLED);
        assert!(recorded_calls(&harness.calls).is_empty());
    }
    // 两层都启用：生成。
    {
        let _env = EnvGuard::set(ENABLE_PROMPT_SUGGESTION_ENV, "1");
        let harness = harness_with(
            passing_conversation(),
            Reply::Text("Run the tests again"),
            true,
            SuggestionConfig::from_env(),
        )
        .with_settings(Some(true));
        assert!(harness.run().await.is_ok());
    }
}

// ─── 取消（AR-PSG-01 的 aborted） ────────────────────────────────────────────

#[tokio::test]
async fn a_cancelled_entry_aborts_before_reading_the_session() {
    let _guard = env_lock();
    let _env = EnvGuard::set(ENABLE_PROMPT_SUGGESTION_ENV, "0");
    // 未注册的会话：一旦读取就会得到 `session_state_error`，用原因码证明入口预检先于读取与开关。
    let harness = harness_with(
        passing_conversation(),
        Reply::Text("unused"),
        false,
        SuggestionConfig::from_env(),
    );
    let signal = CancellationToken::new();
    signal.cancel();
    let error = harness
        .run_with(signal)
        .await
        .expect_err("已取消时不得给出建议");
    assert_eq!(error.0, REASON_ABORTED);
    assert!(recorded_calls(&harness.calls).is_empty());
}

#[tokio::test]
async fn cancellation_during_generation_wins_over_the_model_reply() {
    let harness = harness(Reply::After(
        Duration::from_millis(50),
        "Run the tests again",
    ));
    let signal = CancellationToken::new();
    let canceller = signal.clone();
    let background = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(10)).await;
        canceller.cancel();
    });
    let error = harness
        .run_with(signal)
        .await
        .expect_err("生成后被取消时应按 aborted 抑制");
    background.await.unwrap();
    assert_eq!(error.0, REASON_ABORTED);
    assert_eq!(
        recorded_calls(&harness.calls).len(),
        1,
        "取消发生在模型返回之后，调用已发生"
    );
}

// ─── 重取模式（AR-PSG-06） ───────────────────────────────────────────────────

#[test]
fn a_failed_read_is_retried_exactly_once() {
    let mut attempts = 0;
    let recovered = retry_once(|| {
        attempts += 1;
        if attempts == 1 {
            Err("transient")
        } else {
            Ok("messages")
        }
    });
    assert_eq!(recovered, Ok("messages"));
    assert_eq!(attempts, 2, "读失败后应恰好重读一次");

    let mut attempts = 0;
    let failed: Result<&str, (&str, &str)> = retry_once(|| {
        attempts += 1;
        Err("down")
    });
    assert_eq!(failed, Err(("down", "down")));
    assert_eq!(attempts, 2, "重读仍然失败时不重试第二次");

    let mut attempts = 0;
    let first = retry_once(|| {
        attempts += 1;
        Ok::<_, ()>("messages")
    });
    assert_eq!(first, Ok("messages"));
    assert_eq!(attempts, 1, "首次成功不重读");
}

// ─── 13 项质量过滤（AR-PSG-03） ──────────────────────────────────────────────

#[tokio::test]
async fn quality_checks_reject_candidates_with_their_reason_codes() {
    let cases: [(&str, Reply, &str); 12] = [
        ("空结果", Reply::Text("   "), FilterReason::Empty.as_str()),
        (
            "完成标记",
            Reply::Text("All done"),
            FilterReason::Done.as_str(),
        ),
        (
            "元信息文本",
            Reply::Text("Here is a suggestion for you"),
            FilterReason::MetaText.as_str(),
        ),
        (
            "元信息包裹",
            Reply::Text("<suggestion>Run the tests</suggestion>"),
            FilterReason::MetaWrapped.as_str(),
        ),
        (
            "错误消息",
            Reply::Text("Error: could not reach the service"),
            FilterReason::ErrorMessage.as_str(),
        ),
        (
            "前缀标签",
            Reply::Text("Step: open the config file"),
            FilterReason::PrefixedLabel.as_str(),
        ),
        (
            "单词不足",
            Reply::Text("Deploying"),
            FilterReason::TooFewWords.as_str(),
        ),
        (
            "词数超限",
            Reply::Text("one two three four five six seven eight nine ten eleven twelve thirteen"),
            FilterReason::TooManyWords.as_str(),
        ),
        (
            "多句",
            Reply::Text("Open the file. Then save it."),
            FilterReason::MultipleSentences.as_str(),
        ),
        (
            "格式",
            Reply::Text("Use the flag\nand retry"),
            FilterReason::HasFormatting.as_str(),
        ),
        (
            "评价性",
            Reply::Text("That was helpful, thanks"),
            FilterReason::Evaluative.as_str(),
        ),
        (
            "助手口吻",
            Reply::Text("I will update the parser"),
            FilterReason::CodeagentVoice.as_str(),
        ),
    ];
    for (case, reply, expected) in cases {
        let harness = harness(reply);
        assert_eq!(harness.reason().await, expected, "过滤项：{case}");
        assert_eq!(
            recorded_calls(&harness.calls).len(),
            1,
            "过滤发生在模型调用之后：{case}"
        );
    }
}

#[tokio::test]
async fn over_long_suggestions_are_rejected() {
    // `Reply::Text` 只收 `&'static str`；测试里泄漏一个固定长度的候选。
    let long = Box::leak(format!("{} next", "x".repeat(MAX_SUGGESTION_CHARS)).into_boxed_str());
    let harness = harness(Reply::Text(long));
    assert_eq!(harness.reason().await, FilterReason::TooLong.as_str());
}

#[test]
fn word_and_length_thresholds_match_the_design() {
    let twelve = "one two three four five six seven eight nine ten eleven twelve";
    assert_eq!(twelve.split_whitespace().count(), MAX_SUGGESTION_WORDS);
    assert_eq!(should_filter_suggestion(twelve), None);

    let thirteen = format!("{twelve} thirteen");
    assert_eq!(
        should_filter_suggestion(&thirteen),
        Some(FilterReason::TooManyWords)
    );

    let below_limit = format!("{} ab", "x".repeat(MAX_SUGGESTION_CHARS - 4));
    assert_eq!(below_limit.chars().count(), MAX_SUGGESTION_CHARS - 1);
    assert_eq!(should_filter_suggestion(&below_limit), None);

    let at_limit = format!("{} ab", "x".repeat(MAX_SUGGESTION_CHARS - 3));
    assert_eq!(at_limit.chars().count(), MAX_SUGGESTION_CHARS);
    assert_eq!(
        should_filter_suggestion(&at_limit),
        Some(FilterReason::TooLong)
    );
}

#[test]
fn single_word_allowlist_is_applied_after_the_slash_exemption() {
    assert_eq!(
        should_filter_suggestion("Run"),
        Some(FilterReason::TooFewWords)
    );
    // 白名单单词（大小写不敏感）通过。
    assert_eq!(should_filter_suggestion("Continue"), None);
    assert_eq!(should_filter_suggestion("ok"), None);
    // 斜杠命令豁免：单词命令不必命中白名单。
    assert_eq!(should_filter_suggestion("/continue"), None);
}

#[test]
fn chinese_suggestions_are_counted_by_words_instead_of_whitespace_runs() {
    // 8 个表意文字按 4 个词计，不再是空白切分下的「1 个词」。
    assert_eq!(should_filter_suggestion("继续修复登录问题"), None);
    // 2 个表意文字是 1 个词：白名单外按单词建议过滤。
    assert_eq!(
        should_filter_suggestion("修复"),
        Some(FilterReason::TooFewWords)
    );
    // 中文单词白名单与英文白名单在同一处判定。
    assert_eq!(should_filter_suggestion("继续"), None);
    // 混排：4 个表意文字按 2 个词计，再加 1 个非中日韩单词段。
    assert_eq!(should_filter_suggestion("修复login问题"), None);
}

#[test]
fn chinese_word_limit_is_twelve_words_for_twenty_four_characters() {
    let at_limit = "请帮我把这个函数改成异步实现并且补上单元测试用例";
    assert_eq!(at_limit.chars().count(), 24);
    assert_eq!(should_filter_suggestion(at_limit), None);

    let over_limit = "请帮我把这个函数改成异步实现并且补上单元测试用例吧";
    assert_eq!(over_limit.chars().count(), 25);
    assert_eq!(
        should_filter_suggestion(over_limit),
        Some(FilterReason::TooManyWords)
    );
}

#[test]
fn chinese_sentence_terminators_split_sentences() {
    assert_eq!(
        should_filter_suggestion("打开文件。然后保存"),
        Some(FilterReason::MultipleSentences)
    );
    // 逗号不是句末标点。
    assert_eq!(should_filter_suggestion("打开文件，然后保存"), None);
}

#[tokio::test]
async fn a_chinese_suggestion_reaches_the_caller() {
    let harness = harness(Reply::Text("继续修复登录问题"));

    let suggestion = harness.run().await.expect("中文建议应通过质量过滤");

    assert_eq!(suggestion.text, "继续修复登录问题");
}

#[test]
fn suppression_reasons_cover_the_design_list_but_not_session_errors() {
    // 门控、过滤与 LLM 失败：设计稿的「200 全 null」。
    for reason in [
        REASON_DISABLED,
        REASON_EARLY_CONVERSATION,
        REASON_LAST_RESPONSE_ERROR,
        REASON_CACHE_COLD,
        REASON_PLAN_MODE,
        REASON_ABORTED,
        REASON_NO_CONTEXT,
        REASON_MODEL_UNAVAILABLE,
        REASON_MODEL_FAILED,
        REASON_MODEL_TIMEOUT,
        REASON_NO_TEXT,
    ] {
        assert!(is_suppressed_reason(reason), "{reason} 应按抑制处理");
    }
    for filter in FilterReason::ALL {
        assert!(
            is_suppressed_reason(filter.as_str()),
            "{:?} 应按抑制处理",
            filter
        );
    }
    // 会话读取失败与未知原因码按内部错误处理。
    assert!(!is_suppressed_reason(REASON_SESSION_STATE));
    assert!(!is_suppressed_reason("unknown_reason"));
}

#[tokio::test]
async fn a_passing_suggestion_returns_text_prompt_id_and_generation_request_id() {
    let harness = harness(Reply::Text("  Run the tests again  "));
    let suggestion = harness.run().await.expect("候选应通过质量过滤");

    assert_eq!(suggestion.text, "Run the tests again");
    assert_eq!(suggestion.prompt_id.as_deref(), Some(PROMPT_ID));
    assert!(
        suggestion
            .generation_request_id
            .as_deref()
            .is_some_and(|request_id| !request_id.is_empty()),
        "生成请求 ID 用于遥测关联"
    );

    // 旁路语义：不写会话历史。
    assert_eq!(harness.fake.append_attempts(), 0, "建议不得写会话历史");
    assert_eq!(
        harness.fake.messages_snapshot().len(),
        passing_conversation().len(),
        "消息视图保持不变"
    );
}

// ─── 旁路模型调用（AR-PSG-02） ────────────────────────────────────────────────

#[tokio::test]
async fn the_suggestion_goes_to_the_main_model_in_a_single_shot_context() {
    let harness = harness(Reply::Text("Run the tests again"));
    harness.run().await.expect("候选应通过质量过滤");

    let calls = recorded_calls(&harness.calls);
    let [call] = calls.as_slice() else {
        panic!("建议生成应恰好调用模型一次");
    };
    assert_eq!(call.model, "main");
    assert_eq!(
        call.messages,
        [
            KernelMessage::System(SUGGESTION_PROMPT.to_owned()),
            KernelMessage::User(
                "why does login fail\nBecause the token expired.\nfix it\nFixed the token refresh."
                    .to_owned()
            ),
        ]
    );
    assert_eq!(call.remaining_tokens, SUGGESTION_OUTPUT_MAX_TOKENS);
    assert_eq!(call.session_id.as_ref(), Some(&sid(SESSION)));
    assert_eq!(call.turn_id, None, "建议生成不属于任何轮次");
    assert!(call.single_shot, "旁路补全只尝试一次");
    assert_eq!(call.max_attempts, Some(NonZeroU32::MIN));
    assert!(call.deadline > call.received_at, "截止时间必须在调用之后");
    assert!(
        call.deadline <= call.received_at + SUGGESTION_CALL_TIMEOUT,
        "截止时间不得超过建议生成的超时"
    );
}

#[tokio::test]
async fn model_failures_and_non_text_replies_are_reported() {
    let failed = harness(Reply::Fail);
    assert_eq!(failed.reason().await, REASON_MODEL_FAILED);
    assert_eq!(recorded_calls(&failed.calls).len(), 1, "失败不重试");

    let tool = harness(Reply::Tool);
    assert_eq!(tool.reason().await, REASON_NO_TEXT);
}

#[tokio::test]
async fn a_model_call_that_never_answers_gives_up_at_the_deadline() {
    let mut harness = harness(Reply::Hang);
    harness.suggestion.call_timeout = Duration::from_millis(30);
    let started = std::time::Instant::now();
    assert_eq!(harness.reason().await, REASON_MODEL_TIMEOUT);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn generation_needs_a_model_catalog() {
    let fake = FakeSession::new();
    fake.register(&sid(SESSION));
    fake.set_messages(passing_conversation());
    let session = Arc::new(SessionService {
        api: Box::new(fake.clone()),
    });
    let empty = Arc::new(empty_catalog(model_ref("missing")));
    for suggestion in [
        ContextPromptSuggestion::without_catalog(session.clone()),
        ContextPromptSuggestion::new(session, empty),
    ] {
        let suggestion = suggestion.with_config(SuggestionConfig::enabled());
        let error = suggestion
            .suggest_next(&sid(SESSION), None)
            .await
            .expect_err("模型不可用时不得给出建议");
        assert_eq!(error.0, REASON_MODEL_UNAVAILABLE);
    }
}

// ─── 会话读取与环境开关 ──────────────────────────────────────────────────────

#[tokio::test]
async fn an_unreadable_session_is_reported_without_a_model_call() {
    let harness = harness_with(
        passing_conversation(),
        Reply::Text("unused"),
        false,
        SuggestionConfig::enabled(),
    );
    assert_eq!(harness.reason().await, REASON_SESSION_STATE);
    assert!(
        recorded_calls(&harness.calls).is_empty(),
        "会话读取失败时不得调用模型"
    );
}

/// 在用例期间设置/清除环境变量，结束时恢复以避免污染同进程其他用例。
struct EnvGuard {
    name: &'static str,
    previous: Option<String>,
}

impl EnvGuard {
    fn set(name: &'static str, value: &str) -> Self {
        let previous = std::env::var(name).ok();
        // SAFETY: 环境开关用例持 `env_lock` 串行，没有并发读写。
        unsafe { std::env::set_var(name, value) };
        Self { name, previous }
    }

    fn unset(name: &'static str) -> Self {
        let previous = std::env::var(name).ok();
        // SAFETY: 环境开关用例持 `env_lock` 串行，没有并发读写。
        unsafe { std::env::remove_var(name) };
        Self { name, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        // SAFETY: 守卫在 `env_lock` 作用域内析构。
        unsafe {
            match &self.previous {
                Some(value) => std::env::set_var(self.name, value),
                None => std::env::remove_var(self.name),
            }
        }
    }
}

#[test]
fn the_env_switch_is_enabled_unless_it_is_falsy() {
    let _guard = env_lock();
    for value in ["", "0", "false"] {
        let _env = EnvGuard::set(ENABLE_PROMPT_SUGGESTION_ENV, value);
        assert!(
            !SuggestionConfig::from_env().enabled,
            "{value:?} 应按 falsy 关闭"
        );
    }
    for value in ["1", "true"] {
        let _env = EnvGuard::set(ENABLE_PROMPT_SUGGESTION_ENV, value);
        assert!(SuggestionConfig::from_env().enabled, "{value:?} 应按启用");
    }
    let _env = EnvGuard::unset(ENABLE_PROMPT_SUGGESTION_ENV);
    assert!(SuggestionConfig::from_env().enabled, "未设置时按启用");
}

#[tokio::test]
async fn a_disabled_switch_does_not_read_the_session_or_call_the_model() {
    let _guard = env_lock();
    let _env = EnvGuard::set(ENABLE_PROMPT_SUGGESTION_ENV, "0");
    // 未注册的会话：一旦读取消息视图就会得到 `session_state_error`，用原因码证明没有读。
    let harness = harness_with(
        passing_conversation(),
        Reply::Text("unused"),
        false,
        SuggestionConfig::from_env(),
    );
    assert_eq!(harness.reason().await, REASON_DISABLED);
    assert!(
        recorded_calls(&harness.calls).is_empty(),
        "功能关闭时不得调用模型"
    );
}

// ─── 上下文抽取 ──────────────────────────────────────────────────────────────

#[test]
fn conversation_context_keeps_user_and_assistant_text_only() {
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
            ],
        ),
        message(
            "t1",
            Message::Tool,
            vec![MessageBlock::Text {
                text: "tool output".into(),
            }],
        ),
        command_message(
            "c1",
            vec![MessageBlock::Text {
                text: "/run tests".into(),
            }],
        ),
        with_api_error(assistant_message("a2", "upstream error")),
    ];

    assert_eq!(
        conversation_context(&messages).as_deref(),
        Some("fix login\nLooking into it\n/run tests"),
        "只取用户与助手的对话、命令消息里的文本块，排除 API 错误"
    );
}

#[test]
fn conversation_context_keeps_the_most_recent_messages_and_characters() {
    let messages = (0..SUGGESTION_CONTEXT_MAX_MESSAGES + 5)
        .map(|index| user_message(&format!("u{index}"), &format!("message {index}")))
        .collect::<Vec<_>>();
    let context = conversation_context(&messages).expect("有对话文本");
    assert_eq!(
        context.lines().count(),
        SUGGESTION_CONTEXT_MAX_MESSAGES,
        "只保留最近的消息"
    );
    assert!(context.starts_with("message 5"));

    let long = user_message("u1", &"中".repeat(SUGGESTION_CONTEXT_MAX_CHARS + 100));
    let context = conversation_context(&[long]).expect("有对话文本");
    assert_eq!(
        context.chars().count(),
        SUGGESTION_CONTEXT_MAX_CHARS,
        "超出上限时取尾部"
    );
}

#[test]
fn a_conversation_without_dialogue_text_has_no_context() {
    let messages = vec![
        message(
            "sys",
            Message::System,
            vec![MessageBlock::Text {
                text: "system prompt".into(),
            }],
        ),
        user_message("u1", "   "),
    ];
    assert_eq!(conversation_context(&messages), None);
}
