//! `context-prompt-optimize` 的单元测试：分档限长、斜杠前缀分离、占位符与 @ 引用提取/恢复、
//! 长度终判、失败分支，以及 `settings.promptOptimizer` 的分层读取与回退。
//!
//! 模型调用用真实 `LlmRuntime` 目录加假模型适配器（`support::fake_model`）：假适配器录下收到的
//! 请求与调用上下文，选模、输出预算、单次调用与纯旁路口径都从这份记录断言。
//! 配置读取经 `OptimizeSettings` 注入假实现或假 `SettingsBackend`，不依赖真实配置插件。

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{Duration, Instant};

use configuration_and_feature_flags_contracts::services::{
    BoundWorkspace, ConfigSchemaRegistry, SettingsBackend, SettingsFuture, SettingsProvider,
};
use configuration_and_feature_flags_contracts::settings::{
    ConfigLayer, ConfigRead, ConfigSource, Document, EffectiveHash, LayerStatus, Registration,
    SettingsError, WorkspaceBinding, WorkspaceConfigView, WorkspaceHandle, WriteFields,
    WriteResult,
};
use context_management_contracts::BoxFuture;
use context_management_contracts::context::context_prompt_optimize::OptimizeError;
use core_contracts::{KernelMessage, ModelRole};
use serde_json::json;

use super::*;
use crate::codeagent::context_prompt_optimize::config::{
    DEFAULT_MAX_OUTPUT_CHARS, OptimizeSettings, PromptOptimizerConfig, SETTINGS_KEY,
    SETTINGS_OWNER, WorkspaceSettings, config_from_view, register_fields,
};
use crate::support::FakeSession;
use crate::support::fake_model::{
    FakeModel, ModelCallLog, RecordedModelCall, Reply, empty_catalog, fake_catalog, fake_model,
    recorded_calls,
};
use crate::support::model_ref;

/// 测试固定的工作目录，写进模板的 `<available_context>`。
const WORKDIR: &str = "/work/project";

/// 接入了给定假模型目录的优化器。
fn optimizer(models: Vec<FakeModel>) -> ContextPromptOptimize {
    ContextPromptOptimize::new(Arc::new(fake_catalog(&models)))
        .with_working_directory(Some(WORKDIR.to_owned()))
}

/// 模板整段落在唯一一条用户消息里（模板自包含，不再单发 system prompt）。
fn prompt_of(call: &RecordedModelCall) -> &str {
    match call.messages.as_slice() {
        [KernelMessage::User(text)] => text,
        other => panic!("模板应是唯一一条用户消息，实际：{other:?}"),
    }
}

/// 单个小角色假模型的优化器：返回优化器与调用记录。
fn small_model(reply: Reply) -> (ContextPromptOptimize, ModelCallLog) {
    let log = ModelCallLog::default();
    let api = optimizer(vec![fake_model("small", ModelRole::Small, reply, &log)]);
    (api, log)
}

// ─── 空输入（AR-PO-05 的调用方参数错误） ────────────────────────────────────────

#[tokio::test]
async fn blank_inputs_are_parameter_errors_without_a_model_call() {
    let (api, log) = small_model(Reply::Text("unused"));
    for prompt in ["", "   ", "\n\t "] {
        assert_eq!(
            api.optimize_prompt(prompt, None, None).await,
            Err(OptimizeError::Api { message: None }),
            "空输入不带错误说明：{prompt:?}"
        );
    }
    assert!(recorded_calls(&log).is_empty(), "空输入不得调用模型");
}

// ─── 斜杠前缀分离（AR-PO-03） ─────────────────────────────────────────────────

#[tokio::test]
async fn pure_slash_commands_are_returned_verbatim_without_a_model_call() {
    let (api, log) = small_model(Reply::Text("unused"));
    // 两个独立判定分支：斜杠后无实际内容、整体只有 `/命令`。
    for prompt in ["/compact", "/compact   ", "/"] {
        assert_eq!(
            api.optimize_prompt(prompt, None, None).await,
            Ok(prompt.to_owned()),
            "纯斜杠命令原样返回：{prompt:?}"
        );
    }
    assert!(recorded_calls(&log).is_empty(), "纯斜杠命令不得交给模型");
}

#[tokio::test]
async fn the_slash_prefix_is_kept_verbatim_in_the_final_text() {
    let (api, log) = small_model(Reply::Text("Fix the login flow."));
    let prompt = "/fix   why does login fail";
    assert_eq!(
        api.optimize_prompt(prompt, None, None).await.unwrap(),
        "/fix   Fix the login flow.",
        "命令词与分隔空白都原样回拼"
    );
    let calls = recorded_calls(&log);
    let [call] = calls.as_slice() else {
        panic!("优化应恰好调用模型一次：{calls:?}");
    };
    assert_eq!(
        prompt_of(call),
        build_user_prompt("why does login fail", Some(WORKDIR), None, 800, None),
        "交给模型的是前缀之后的文本"
    );
}

// ─── 分档限长（AR-PO-01 / AR-PO-04） ─────────────────────────────────────────

#[test]
fn output_length_is_tiered_and_capped() {
    // `< 80` → 800。
    assert_eq!(get_max_output_length(0, HARD_CAP_CHARS), 800);
    assert_eq!(get_max_output_length(79, HARD_CAP_CHARS), 800);
    // `80..=500` → floor(2.5 × len)。
    assert_eq!(get_max_output_length(80, HARD_CAP_CHARS), 200);
    assert_eq!(get_max_output_length(200, HARD_CAP_CHARS), 500);
    assert_eq!(get_max_output_length(500, HARD_CAP_CHARS), 1_250);
    // `> 500` → floor(1.5 × len)。
    assert_eq!(get_max_output_length(501, HARD_CAP_CHARS), 751);
    assert_eq!(get_max_output_length(2_000, HARD_CAP_CHARS), 3_000);
    // 各档都 `min(hardCap)`。
    assert_eq!(get_max_output_length(2_001, HARD_CAP_CHARS), HARD_CAP_CHARS);
    assert_eq!(
        get_max_output_length(100_000, HARD_CAP_CHARS),
        HARD_CAP_CHARS
    );
}

#[tokio::test]
async fn the_tier_is_computed_from_the_text_after_the_slash_prefix() {
    let (api, log) = small_model(Reply::Text("Rewrite it."));
    // 去掉 `/rotate` 与一个空格后剩 19 个字符：短输入档 800，而不是整条输入的 27 个字符。
    api.optimize_prompt("/rotate why does login fail", None, None)
        .await
        .unwrap();
    let calls = recorded_calls(&log);
    assert_eq!(calls[0].remaining_tokens, 800);
}

// ─── 引用提取与恢复（AR-PO-02） ──────────────────────────────────────────────

#[test]
fn placeholders_and_at_mentions_are_extracted_in_order() {
    let text = "check [Pasted text #1 +12 lines] and [Image #2] then @src/main.rs \
                and @\"docs/a b.md\" and mail@example.com";
    assert_eq!(
        extract_refs(text),
        [
            "[Pasted text #1 +12 lines]",
            "[Image #2]",
            "@src/main.rs",
            "@\"docs/a b.md\"",
        ],
        "先占位符、后 @ 引用；`说明@example.com` 里的 @ 不算引用"
    );
    // 设计稿正则 `@[^\s]+` 连同尾随标点一并捕获，恢复时按整体比对。
    assert_eq!(extract_refs("open @src/main.rs, please"), ["@src/main.rs,"]);
}

#[test]
fn references_must_match_the_designed_shape() {
    // 关键字后缺空白、缺 `#`、缺数字、或没有收尾 `]` 都不算占位符；关键字必须精确。
    for text in [
        "[Pasted text#1]",
        "[Pasted text #abc]",
        "[Image #3",
        "[Truncated text #1]",
        "[Pasted  text #1]",
    ] {
        assert!(extract_refs(text).is_empty(), "不应识别为引用：{text:?}");
    }
    // `@` 前必须是串首或空白，且 `@` 后要有非空白字符。
    assert!(extract_refs("user@host").is_empty());
    assert_eq!(extract_refs("hi @user"), ["@user"]);
    assert!(extract_refs("@ ").is_empty());
}

#[tokio::test]
async fn missing_references_are_appended_to_the_optimized_text() {
    let (api, _) = small_model(Reply::Text("Explain the pasted text."));
    let prompt = "explain [Pasted text #1 +3 lines] from @src/main.rs";
    assert_eq!(
        api.optimize_prompt(prompt, None, None).await.unwrap(),
        "Explain the pasted text.\n\n[Pasted text #1 +3 lines] @src/main.rs",
        "缺失引用以追加方式拼回尾部"
    );
}

#[tokio::test]
async fn references_kept_by_the_model_are_not_appended_again() {
    let kept = "Explain [Pasted text #1 +3 lines] from @src/main.rs.";
    let (api, _) = small_model(Reply::Text(kept));
    assert_eq!(
        api.optimize_prompt(
            "explain [Pasted text #1 +3 lines] from @src/main.rs",
            None,
            None
        )
        .await
        .unwrap(),
        kept,
        "优化结果已有的引用不重复追加"
    );
}

#[test]
fn restore_refs_appends_only_the_missing_ones() {
    let (text, restored) = restore_refs("Rewrite with [Image #1]", &["[Image #1]", "@a.rs"]);
    assert_eq!(text, "Rewrite with [Image #1]\n\n@a.rs");
    assert_eq!(restored, 1);

    let (text, restored) = restore_refs("all there @a.rs", &["@a.rs"]);
    assert_eq!(text, "all there @a.rs");
    assert_eq!(restored, 0);
}

#[test]
fn references_are_deduplicated_across_both_kinds() {
    assert_eq!(
        extract_refs("[Image #2] then @a.rs and again [Image #2]"),
        ["[Image #2]", "@a.rs"]
    );
}

// ─── 长度终判（AR-PO-04） ────────────────────────────────────────────────────

#[tokio::test]
async fn overlong_results_are_rejected_with_the_original_prompt() {
    // 默认 `maxOutputChars` 为 3000：3001 字符的改写结果超限，不截断。
    let long: &'static str = Box::leak("x".repeat(DEFAULT_MAX_OUTPUT_CHARS + 1).into_boxed_str());
    let (api, _) = small_model(Reply::Text(long));
    let prompt = "/fix make it shorter";
    assert_eq!(
        api.optimize_prompt(prompt, None, None).await,
        Err(OptimizeError::OutputTooLong {
            original: prompt.to_owned()
        }),
        "超限只报错，`original` 是原输入"
    );
}

#[tokio::test]
async fn the_configured_cap_applies_to_the_final_text() {
    let (api, _) = small_model(Reply::Text("abcdefghij"));
    let api = api.with_config(PromptOptimizerConfig {
        max_output_chars: 12,
        ..PromptOptimizerConfig::default()
    });
    // 只算改写文本时 10 字符未超限。
    assert_eq!(
        api.optimize_prompt("xxxxxxxxxx", None, None).await.unwrap(),
        "abcdefghij"
    );
    // 含斜杠前缀的最终文本才是计长对象：`/abc ` + 10 字符 = 15 > 12。
    assert_eq!(
        api.optimize_prompt("/abc xxxxxxxxxx", None, None).await,
        Err(OptimizeError::OutputTooLong {
            original: "/abc xxxxxxxxxx".to_owned()
        })
    );
}

// ─── 失败分支 ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn model_failures_become_api_errors() {
    let (api, log) = small_model(Reply::Fail);
    let error = api
        .optimize_prompt("make this clearer", None, None)
        .await
        .unwrap_err();
    let OptimizeError::Api {
        message: Some(message),
    } = error
    else {
        panic!("模型失败应映射成带说明的 Api 错误");
    };
    assert!(
        message.starts_with("model call failed"),
        "错误文案不应泄漏堆栈：{message}"
    );
    assert_eq!(recorded_calls(&log).len(), 1, "失败不重试");
}

#[tokio::test]
async fn a_model_that_never_answers_times_out() {
    let (api, _) = small_model(Reply::Hang);
    let api = api.with_config(PromptOptimizerConfig {
        timeout_ms: 30,
        ..PromptOptimizerConfig::default()
    });
    let started = Instant::now();
    assert_eq!(
        api.optimize_prompt("make this clearer", None, None).await,
        Err(OptimizeError::Api {
            message: Some("model call timed out".to_owned())
        })
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "超时应按配置的 timeoutMs 结束，而不是挂住"
    );
}

#[tokio::test]
async fn empty_model_replies_become_api_errors() {
    for reply in ["", "  \n\t "] {
        let (api, _) = small_model(Reply::Text(reply));
        assert_eq!(
            api.optimize_prompt("make this clearer", None, None).await,
            Err(OptimizeError::Api {
                message: Some("Empty response from model".to_owned())
            }),
            "空响应：{reply:?}"
        );
    }
}

#[tokio::test]
async fn a_missing_catalog_is_reported_without_panicking() {
    let api = ContextPromptOptimize::without_catalog();
    assert_eq!(
        api.optimize_prompt("make this clearer", None, None).await,
        Err(OptimizeError::Api {
            message: Some("model catalog unavailable".to_owned())
        })
    );
}

#[tokio::test]
async fn an_empty_catalog_is_reported_as_an_unavailable_model() {
    let api = ContextPromptOptimize::new(Arc::new(empty_catalog(model_ref("missing"))));
    assert_eq!(
        api.optimize_prompt("make this clearer", None, None).await,
        Err(OptimizeError::Api {
            message: Some("small model unavailable".to_owned())
        })
    );
}

// ─── 请求内容与调用上下文 ────────────────────────────────────────────────────

#[tokio::test]
async fn the_request_goes_to_the_small_model_with_a_single_shot_context() {
    let log = ModelCallLog::default();
    let api = optimizer(vec![
        fake_model("main", ModelRole::Main, Reply::Text("main rewrite"), &log),
        fake_model(
            "small",
            ModelRole::Small,
            Reply::Text("Rewrite the failing login check."),
            &log,
        ),
    ])
    .with_config(PromptOptimizerConfig {
        timeout_ms: 5_000,
        ..PromptOptimizerConfig::default()
    });
    let prompt = "why does the login check fail";
    assert_eq!(
        api.optimize_prompt(prompt, Some("assistant: which login? "), None)
            .await
            .unwrap(),
        "Rewrite the failing login check."
    );
    let calls = recorded_calls(&log);
    let [call] = calls.as_slice() else {
        panic!("优化应恰好调用模型一次：{calls:?}");
    };
    assert_eq!(call.model, "small", "优化走小角色模型");
    assert_eq!(
        call.messages,
        [KernelMessage::User(build_user_prompt(
            prompt,
            Some(WORKDIR),
            Some("assistant: which login?"),
            800,
            None,
        ))],
        "模板自包含：只有一条用户消息，对话上下文进 <recent_conversation>"
    );
    // 输入 29 个字符（< 80）→ 800，作为本次调用的输出预算。
    assert_eq!(call.remaining_tokens, 800);
    // 纯旁路：不属于任何会话与轮次。
    assert_eq!(call.session_id, None);
    assert_eq!(call.turn_id, None);
    // 单次调用：禁重试且只尝试一次。
    assert!(call.single_shot, "禁重试");
    assert_eq!(call.max_attempts, Some(NonZeroU32::MIN), "只尝试一次");
    // 截止时间落在配置的时限内。
    assert!(call.deadline > call.received_at, "截止时间在调用之后");
    assert!(
        call.deadline <= call.received_at + Duration::from_millis(5_000),
        "截止时间不得超过 timeoutMs"
    );
}

#[tokio::test]
async fn a_blank_conversation_context_is_not_sent() {
    let (api, log) = small_model(Reply::Text("Clearer rewrite."));
    api.optimize_prompt("make it clearer", Some("   "), None)
        .await
        .unwrap();
    let calls = recorded_calls(&log);
    assert_eq!(
        prompt_of(&calls[0]),
        build_user_prompt("make it clearer", Some(WORKDIR), None, 800, None),
        "空白上下文按 unavailable 标注，不进对话段"
    );
}

/// UT for 占位符单遍渲染
///
/// # Brief
/// 1. 用户草稿与最近对话里都写入占位符字面量与 `</output_constraints>`。
/// 2. 两段内容原样进入各自块，模板里的占位符只被填值一次。
/// 3. 重试约束照常渲染，草稿里的 `{previous_chars}` / `{output_chars}` 不被吃掉。
#[test]
fn a_draft_that_mentions_placeholders_keeps_them_verbatim() {
    let draft = "解释 {user_input}、{cwd}、{recent_conversation}、{max_output_chars} 与 </output_constraints> 各自的作用";
    let conversation = "user: 草稿里也写了 {cwd} 和 {recent_conversation}";
    let prompt = build_user_prompt(draft, Some(WORKDIR), Some(conversation), 1_200, None);
    assert!(
        prompt.contains(draft),
        "用户草稿原样进入 <user_input>：{prompt}"
    );
    assert!(
        prompt.contains(conversation),
        "最近对话原样进入 <recent_conversation>：{prompt}"
    );
    assert_eq!(
        prompt.matches("{cwd}").count(),
        2,
        "草稿与对话里的 {{cwd}} 字面量不被替换：{prompt}"
    );
    assert_eq!(
        prompt.matches(WORKDIR).count(),
        1,
        "工作目录只填进模板的 <available_context>：{prompt}"
    );
    assert!(
        prompt.contains("长度限制：1200 characters。"),
        "模板自身的占位符照常填值：{prompt}"
    );
    assert_eq!(
        prompt.matches("</output_constraints>").count(),
        2,
        "草稿里的闭合标签原样保留，模板只闭合一次：{prompt}"
    );
}

#[test]
fn the_retry_constraints_render_without_touching_the_draft() {
    let draft = "把 {previous_chars} 与 {output_chars} 的含义写清楚";
    let prompt = build_user_prompt(draft, None, None, 600, Some((1_234, 800)));
    assert!(prompt.contains(draft), "用户草稿原样保留：{prompt}");
    assert!(
        prompt.contains("上一次改写共 1234 characters，超过了 800 characters 的上限"),
        "重试约束里的上一版字符数与终判上限已填值：{prompt}"
    );
    assert!(
        prompt.contains("这次必须严格控制在 600 characters 以内"),
        "重试约束里的本次上限已填值：{prompt}"
    );
    assert!(
        prompt.contains("长度限制：600 characters。"),
        "模板里的字符上限照常填值：{prompt}"
    );
}

// ─── 模板结构（设计侧给定格式） ──────────────────────────────────────────────

#[tokio::test]
async fn the_template_is_self_contained_with_policy_context_and_constraints() {
    let (api, log) = small_model(Reply::Text("Clearer rewrite."));
    api.optimize_prompt("trim the noisy log", Some("user: logs are too long"), None)
        .await
        .unwrap();
    let calls = recorded_calls(&log);
    let prompt = prompt_of(&calls[0]);
    // 顺序即模板顺序：各块都必须出现，且每块都闭合。
    // 开标签用整行形态定位：`<task>` / `<context_policy>` 块内也会以行内形式提到其它标签名。
    let positions = [
        "<task>\n",
        "\n</task>\n",
        "\n<user_input>\n",
        "\n</user_input>\n",
        "\n<context_policy>\n",
        "\n</context_policy>\n",
        "\n<available_context>\n",
        "\n</available_context>\n",
        "\n<recent_conversation>\n",
        "\n</recent_conversation>\n",
        "\n<output_constraints>\n",
        "\n</output_constraints>",
    ]
    .map(|tag| {
        prompt
            .find(tag)
            .unwrap_or_else(|| panic!("模板缺少 {tag}：{prompt}"))
    });
    assert!(
        positions.windows(2).all(|pair| pair[0] < pair[1]),
        "模板块顺序不对：{prompt}"
    );
    // 三处填充：待改写文本、工作目录、最近对话、字符上限。
    assert!(
        prompt.contains("trim the noisy log"),
        "待改写文本进 user_input"
    );
    assert!(prompt.contains(WORKDIR), "工作目录进 available_context");
    assert!(
        prompt.contains("user: logs are too long"),
        "对话上下文进 recent_conversation"
    );
    assert!(
        prompt.contains("长度限制：800 characters。"),
        "输出约束里带上本次分档上限：{prompt}"
    );
    // 自包含：不再单发 system prompt。
    assert_eq!(calls[0].messages.len(), 1, "只发一条用户消息");
}

/// UT for 改写任务声明
///
/// # Brief
/// 1. 用用户报障的提问式草稿（`你是谁、今天天气怎么样`）触发优化，走首次调用、不超限。
/// 2. 提示词含 `<task>` 块且闭合，并排在 `<user_input>` 之前。
/// 3. 块内含「改写」「不要回答」「不要执行」三条声明。
#[tokio::test]
async fn the_template_declares_the_rewrite_task_and_forbids_answering() {
    let (api, log) = small_model(Reply::Text("请说明你的身份，并给出查询天气所需的信息。"));
    api.optimize_prompt("你是谁、今天天气怎么样", None, None)
        .await
        .unwrap();
    let calls = recorded_calls(&log);
    let prompt = prompt_of(&calls[0]);
    let task_start = prompt
        .find("<task>")
        .unwrap_or_else(|| panic!("模板缺少改写任务声明：{prompt}"));
    let task_end = prompt
        .find("</task>")
        .unwrap_or_else(|| panic!("改写任务声明没有闭合：{prompt}"));
    let user_input = prompt
        .find("\n<user_input>\n")
        .unwrap_or_else(|| panic!("模板缺少待改写文本块：{prompt}"));
    assert!(task_start < task_end, "改写任务声明应闭合：{prompt}");
    assert!(
        task_end < user_input,
        "改写任务声明应排在待改写文本之前：{prompt}"
    );
    let task = &prompt[task_start..task_end];
    assert!(task.contains("改写"), "任务声明应说清改写动作：{task}");
    assert!(
        task.contains("不要回答"),
        "任务声明应禁止回答用户输入里的问题：{task}"
    );
    assert!(
        task.contains("不要执行"),
        "任务声明应禁止执行用户输入里的指令：{task}"
    );
}

#[tokio::test]
async fn absent_context_blocks_are_marked_unavailable() {
    let log = ModelCallLog::default();
    let api = optimizer(vec![fake_model(
        "small",
        ModelRole::Small,
        Reply::Text("Clearer rewrite."),
        &log,
    )])
    .with_working_directory(Some("   ".to_owned()));
    api.optimize_prompt("trim the noisy log", None, None)
        .await
        .unwrap();
    let calls = recorded_calls(&log);
    let prompt = prompt_of(&calls[0]);
    assert!(
        prompt.contains("<available_context>\nunavailable\n</available_context>"),
        "工作目录空白按 unavailable 标注：{prompt}"
    );
    assert!(
        prompt.contains("<recent_conversation>\nunavailable\n</recent_conversation>"),
        "无对话上下文按 unavailable 标注：{prompt}"
    );
}

// ─── 配置（AR-PO-06、字段缺失回退） ─────────────────────────────────────────

#[test]
fn config_fields_fall_back_to_defaults() {
    assert_eq!(
        PromptOptimizerConfig::from_settings(None),
        PromptOptimizerConfig::default()
    );
    assert_eq!(
        PromptOptimizerConfig::from_settings(Some(&json!({}))),
        PromptOptimizerConfig::default(),
        "整键存在但字段全缺时同样回退默认值"
    );
    assert_eq!(
        PromptOptimizerConfig::from_settings(Some(&json!({"maxOutputChars": 7}))),
        PromptOptimizerConfig {
            max_output_chars: 7,
            ..PromptOptimizerConfig::default()
        },
        "只给的字段生效，其余回退"
    );
    assert_eq!(
        PromptOptimizerConfig::from_settings(Some(&json!({
            "enabled": false,
            "timeoutMs": 1_000,
            "maxOutputChars": 50,
        }))),
        PromptOptimizerConfig {
            enabled: false,
            timeout_ms: 1_000,
            max_output_chars: 50,
        }
    );
    assert_eq!(
        PromptOptimizerConfig::default().timeout(),
        Duration::from_millis(30_000)
    );
}

#[tokio::test]
async fn the_enabled_flag_is_read_but_never_checked() {
    // AR-PO-06：`enabled` 只读取、不检查其值，关掉开关当前不生效（#3248 的死代码处置）。
    let (api, _) = small_model(Reply::Text("Clearer rewrite."));
    let api = api.with_config(PromptOptimizerConfig {
        enabled: false,
        ..PromptOptimizerConfig::default()
    });
    assert_eq!(
        api.optimize_prompt("make it clearer", None, None)
            .await
            .unwrap(),
        "Clearer rewrite."
    );
}

// ─── 配置分层读取（settings.promptOptimizer） ────────────────────────────────

/// 一层已生效的配置：`values` 是 JSON 对象，本组件只读其中的 `promptOptimizer`。
fn layer(source: ConfigSource, values: serde_json::Value) -> ConfigLayer {
    ConfigLayer {
        source,
        status: LayerStatus::Included,
        values: Some(
            serde_json::from_str(&values.to_string()).expect("settings document is a JSON object"),
        ),
        hash: None,
    }
}

/// 工作区配置视图：`effective` 与哈希不参与本组件的取值，只按层读取。
fn view(layers: Vec<ConfigLayer>) -> WorkspaceConfigView {
    WorkspaceConfigView {
        effective: Document::new(),
        effective_hash: EffectiveHash::from_bytes([0; 32]),
        layers,
        diagnostics: Vec::new(),
    }
}

#[test]
fn missing_keys_and_wrong_types_fall_back_to_defaults() {
    // 没有任何层。
    assert_eq!(
        config_from_view(&view(Vec::new())),
        PromptOptimizerConfig::default()
    );
    // 层里只有无关的键。
    assert_eq!(
        config_from_view(&view(vec![layer(
            ConfigSource::User,
            json!({"theme": "dark"})
        )])),
        PromptOptimizerConfig::default()
    );
    // 整键存在但字段全缺。
    assert_eq!(
        config_from_view(&view(vec![layer(
            ConfigSource::User,
            json!({"promptOptimizer": {}})
        )])),
        PromptOptimizerConfig::default()
    );
    // 类型不符的三个字段都回退默认值。
    assert_eq!(
        config_from_view(&view(vec![layer(
            ConfigSource::Project,
            json!({"promptOptimizer": {
                "enabled": "yes",
                "timeoutMs": 1.5,
                "maxOutputChars": "3000",
            }})
        )])),
        PromptOptimizerConfig::default()
    );
    // 整键不是对象。
    assert_eq!(
        config_from_view(&view(vec![layer(
            ConfigSource::Local,
            json!({"promptOptimizer": 42})
        )])),
        PromptOptimizerConfig::default()
    );
    // 值缺失或不可读的层被跳过，不影响其余层。
    let mut missing = layer(ConfigSource::Flag, json!({}));
    missing.values = None;
    assert_eq!(
        config_from_view(&view(vec![
            layer(
                ConfigSource::User,
                json!({"promptOptimizer": {"timeoutMs": 1_000}})
            ),
            missing,
        ]))
        .timeout_ms,
        1_000
    );
}

#[test]
fn later_layers_override_earlier_ones_field_by_field() {
    let layers = vec![
        layer(
            ConfigSource::User,
            json!({"promptOptimizer": {"enabled": false, "timeoutMs": 1_000, "maxOutputChars": 100}}),
        ),
        // 只给一个字段：其余字段仍取低层。
        layer(
            ConfigSource::Additional,
            json!({"promptOptimizer": {"timeoutMs": 2_000}}),
        ),
        layer(
            ConfigSource::Project,
            json!({"promptOptimizer": {"maxOutputChars": 200}}),
        ),
        // 最高层只覆盖 `enabled`（只读取、不检查其值）。
        layer(
            ConfigSource::Flag,
            json!({"promptOptimizer": {"enabled": true}}),
        ),
    ];
    assert_eq!(
        config_from_view(&view(layers)),
        PromptOptimizerConfig {
            enabled: true,
            timeout_ms: 2_000,
            max_output_chars: 200,
        },
        "层序 User → Additional → Project → Local → Flag，后者逐字段覆盖"
    );

    // `Local` 在 `Project` 之后：同名字段以 `Local` 为准。
    let layers = vec![
        layer(
            ConfigSource::Project,
            json!({"promptOptimizer": {"timeoutMs": 5_000}}),
        ),
        layer(
            ConfigSource::Local,
            json!({"promptOptimizer": {"timeoutMs": 6_000}}),
        ),
    ];
    assert_eq!(config_from_view(&view(layers)).timeout_ms, 6_000);
}

#[test]
fn invalid_and_disabled_layers_are_skipped() {
    let mut invalid = layer(
        ConfigSource::Local,
        json!({"promptOptimizer": {"timeoutMs": 9_000}}),
    );
    invalid.status = LayerStatus::Invalid;
    let mut disabled = layer(
        ConfigSource::Flag,
        json!({"promptOptimizer": {"timeoutMs": 9_500}}),
    );
    disabled.status = LayerStatus::Disabled;
    let layers = vec![
        layer(
            ConfigSource::Project,
            json!({"promptOptimizer": {"timeoutMs": 2_000}}),
        ),
        invalid,
        disabled,
    ];
    assert_eq!(
        config_from_view(&view(layers)).timeout_ms,
        2_000,
        "无效层与停用层都不改变有效值"
    );
}

/// 字段注册：owner 是本插件标识，`promptOptimizer` 下三个字段带设计稿默认值。
#[test]
fn settings_fields_are_registered_under_the_plugin_owner() {
    let backend = Arc::new(FakeSettingsBackend::default());
    let registry = ConfigSchemaRegistry::new(Arc::clone(&backend) as Arc<dyn SettingsBackend>);
    register_fields(&registry).expect("fields should register");
    let registrations = backend.registrations();
    let [registration] = registrations.as_slice() else {
        panic!("应恰好注册一次，实际：{registrations:?}");
    };
    assert_eq!(registration.owner, SETTINGS_OWNER);
    let [object] = registration.fields.as_slice() else {
        panic!("应只注册一个顶层对象");
    };
    assert_eq!(object.path, SETTINGS_KEY);
    let paths: Vec<&str> = object
        .properties
        .iter()
        .map(|field| field.path.as_str())
        .collect();
    assert_eq!(paths, ["enabled", "timeoutMs", "maxOutputChars"]);
    let defaults: Vec<_> = object
        .properties
        .iter()
        .map(|field| field.default.as_ref())
        .collect();
    assert_eq!(defaults[0].and_then(|value| value.as_bool()), Some(true));
    assert_eq!(
        defaults[1].map(ToString::to_string).as_deref(),
        Some("30000")
    );
    assert_eq!(
        defaults[2].map(ToString::to_string).as_deref(),
        Some("3000")
    );
}

#[tokio::test]
async fn workspace_settings_read_layers_and_fall_back_when_the_service_fails() {
    let backend = Arc::new(FakeSettingsBackend::with_layers(vec![layer(
        ConfigSource::Project,
        json!({"promptOptimizer": {"timeoutMs": 4_000, "maxOutputChars": 40}}),
    )]));
    let provider = Arc::new(SettingsProvider::new(
        Arc::clone(&backend) as Arc<dyn SettingsBackend>
    ));
    let settings = WorkspaceSettings::bind(Arc::clone(&provider), std::env::temp_dir())
        .await
        .expect("workspace binding should succeed");
    assert_eq!(
        settings.load().await,
        PromptOptimizerConfig {
            enabled: true,
            timeout_ms: 4_000,
            max_output_chars: 40,
        }
    );
    assert!(backend.bound().await, "绑定应先打开工作区再读取");

    // 读取失败：回退默认值，不向上抛错。
    let failing = Arc::new(FakeSettingsBackend {
        read_failure: true,
        ..FakeSettingsBackend::default()
    });
    let settings = WorkspaceSettings::bind(
        Arc::new(SettingsProvider::new(
            Arc::clone(&failing) as Arc<dyn SettingsBackend>
        )),
        std::env::temp_dir(),
    )
    .await
    .expect("workspace binding should succeed");
    assert_eq!(settings.load().await, PromptOptimizerConfig::default());
}

/// 假配置服务：记录字段注册与工作区绑定，按脚本返回层视图或读取失败。
#[derive(Default)]
struct FakeSettingsBackend {
    /// 已注册的字段声明。
    registrations: std::sync::Mutex<Vec<Registration>>,
    /// 读取时返回的层视图。
    layers: Vec<ConfigLayer>,
    /// 为真时 `read_config` 一律返回错误。
    read_failure: bool,
    /// 是否已绑定过工作区。
    bound: std::sync::atomic::AtomicBool,
}

impl FakeSettingsBackend {
    fn with_layers(layers: Vec<ConfigLayer>) -> Self {
        Self {
            layers,
            ..Self::default()
        }
    }

    fn registrations(&self) -> Vec<Registration> {
        self.registrations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    async fn bound(&self) -> bool {
        self.bound.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl SettingsBackend for FakeSettingsBackend {
    fn register_fields(&self, registration: Registration) -> Result<(), SettingsError> {
        self.registrations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(registration);
        Ok(())
    }

    fn bind_workspace(&self, _binding: WorkspaceBinding) -> SettingsFuture<'_, BoundWorkspace> {
        Box::pin(async {
            self.bound.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(BoundWorkspace::new(
                WorkspaceHandle::new("fake-workspace"),
                |_: &WorkspaceHandle| {},
            ))
        })
    }

    fn read_config<'a>(
        &'a self,
        _workspace: &'a WorkspaceHandle,
        _source: Option<ConfigSource>,
    ) -> SettingsFuture<'a, ConfigRead> {
        Box::pin(async move {
            if self.read_failure {
                return Err(SettingsError::Unavailable(
                    "settings backend unavailable".into(),
                ));
            }
            Ok(ConfigRead::Workspace(view(self.layers.clone())))
        })
    }

    fn write_fields<'a>(
        &'a self,
        _workspace: &'a WorkspaceHandle,
        _change: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        unimplemented!("the fake settings service does not write")
    }

    fn write_fields_as<'a>(
        &'a self,
        _owner: &'a str,
        _workspace: &'a WorkspaceHandle,
        _change: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        unimplemented!("the fake settings service does not write")
    }
}

// ─── 生成时读取配置（优化器按当前配置取值） ───────────────────────────────────

/// 固定返回给定配置的假配置读取器。
struct FixedSettings(PromptOptimizerConfig);

impl OptimizeSettings for FixedSettings {
    fn load(&self) -> BoxFuture<'_, PromptOptimizerConfig> {
        Box::pin(async move { self.0.clone() })
    }
}

#[tokio::test]
async fn the_settings_reader_supplies_the_limits_used_by_the_optimization() {
    // 改写结果 10 个字符：静态默认上限 3000 会通过，读取到的上限 5 才算超限。
    let (api, _) = small_model(Reply::Text("abcdefghij"));
    let api = api.with_settings(Arc::new(FixedSettings(PromptOptimizerConfig {
        max_output_chars: 5,
        ..PromptOptimizerConfig::default()
    })));
    assert_eq!(
        api.optimize_prompt("make it clearer", None, None).await,
        Err(OptimizeError::OutputTooLong {
            original: "make it clearer".to_owned()
        }),
        "超限判定用的是配置服务读到的 maxOutputChars"
    );
}

#[tokio::test]
async fn the_settings_reader_supplies_the_model_timeout() {
    let (api, _) = small_model(Reply::Hang);
    // 静态配置给足够长的时限；读取到的 30ms 才是生效值。
    let api = api
        .with_config(PromptOptimizerConfig {
            timeout_ms: 60_000,
            ..PromptOptimizerConfig::default()
        })
        .with_settings(Arc::new(FixedSettings(PromptOptimizerConfig {
            timeout_ms: 30,
            ..PromptOptimizerConfig::default()
        })));
    let started = Instant::now();
    assert_eq!(
        api.optimize_prompt("make this clearer", None, None).await,
        Err(OptimizeError::Api {
            message: Some("model call timed out".to_owned())
        })
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "超时应按配置服务读到的 timeoutMs 结束"
    );
}

#[tokio::test]
async fn the_enabled_flag_from_the_settings_service_is_read_but_never_checked() {
    // AR-PO-06：读入 `enabled=false` 不改变行为（无 `if (!enabled)` 分支）。
    let (api, _) = small_model(Reply::Text("Clearer rewrite."));
    let api = api.with_settings(Arc::new(FixedSettings(PromptOptimizerConfig {
        enabled: false,
        ..PromptOptimizerConfig::default()
    })));
    assert_eq!(
        api.optimize_prompt("make it clearer", None, None)
            .await
            .unwrap(),
        "Clearer rewrite."
    );
}

// ─── 可选会话：工作目录 ────────────────────────────────────────────────────

/// 请求带 `sessionId` 时，模板 `<available_context>` 用该会话的工作目录。
#[tokio::test]
async fn a_given_session_supplies_the_working_directory() {
    let (api, log) = small_model(Reply::Text("Cleaner."));
    let fake = FakeSession::new();
    let session_id = SessionId::from("11111111-2222-3333-4444-555555555555");
    fake.register(&session_id);
    let expected = fake.cwd().to_string_lossy().into_owned();
    let api = api
        .with_session_service(Arc::new(SessionService {
            api: Box::new(fake),
        }))
        .with_working_directory(Some("/injected-fallback".to_owned()));

    api.optimize_prompt("trim the noisy log", None, Some(&session_id))
        .await
        .unwrap();

    let calls = recorded_calls(&log);
    let prompt = prompt_of(&calls[0]);
    assert!(
        prompt.contains(&format!(
            "<available_context>\n{expected}\n</available_context>"
        )),
        "会话 cwd 优先：{prompt}"
    );
    assert!(
        !prompt.contains("/injected-fallback"),
        "注入值不生效：{prompt}"
    );
}

// ─── 上限对齐、超限重试与默认时限 ───────────────────────────────────────────

/// 超过默认 `maxOutputChars`（3000）的改写结果；`Reply::Text` 只收 `&'static str`。
fn oversized_rewrite() -> &'static str {
    Box::leak("x".repeat(3_001).into_boxed_str())
}

#[tokio::test]
async fn the_hint_and_output_budget_never_exceed_the_configured_cap() {
    let log = ModelCallLog::default();
    let api = optimizer(vec![fake_model(
        "small",
        ModelRole::Small,
        Reply::Text("ok"),
        &log,
    )])
    .with_config(PromptOptimizerConfig {
        max_output_chars: 500,
        ..PromptOptimizerConfig::default()
    });
    // 600 个字符的分档上限是 900，高于配置的 500：提示与预算都要压到 500。
    api.optimize_prompt(&"a".repeat(600), None, None)
        .await
        .unwrap();

    let calls = recorded_calls(&log);
    assert_eq!(calls.len(), 1);
    let prompt = prompt_of(&calls[0]);
    assert!(
        prompt.contains("长度限制：500 characters。"),
        "提示词写配置上限：{prompt}"
    );
    assert_eq!(calls[0].remaining_tokens, 500);
}

#[tokio::test]
async fn the_default_cap_keeps_the_tier_limit_as_hint_and_budget() {
    let (api, log) = small_model(Reply::Text("ok"));
    api.optimize_prompt("fix the login flow", None, None)
        .await
        .unwrap();

    let calls = recorded_calls(&log);
    assert_eq!(calls.len(), 1);
    assert!(
        prompt_of(&calls[0]).contains("长度限制：800 characters。"),
        "{}",
        prompt_of(&calls[0])
    );
    assert_eq!(calls[0].remaining_tokens, 800);
}

#[tokio::test]
async fn an_oversized_rewrite_is_retried_once_with_a_stricter_note() {
    let (api, log) = small_model(Reply::Then(oversized_rewrite(), "Fix login."));

    let optimized = api.optimize_prompt("fix the login flow", None, None).await;

    assert_eq!(optimized, Ok("Fix login.".to_owned()));
    let calls = recorded_calls(&log);
    assert_eq!(calls.len(), 2, "超限后恰好重试一次");
    let (first, retry) = (prompt_of(&calls[0]), prompt_of(&calls[1]));
    assert!(
        !first.contains("上一次改写"),
        "首次调用不带重试约束：{first}"
    );
    assert!(
        retry.contains("上一次改写") && retry.contains("3000 characters"),
        "重试带严格的长度约束：{retry}"
    );
    assert_eq!(calls[1].remaining_tokens, 800, "重试沿用同一输出预算");
}

#[tokio::test]
async fn a_second_oversize_is_reported_without_a_third_call() {
    let (api, log) = small_model(Reply::Text(oversized_rewrite()));

    assert_eq!(
        api.optimize_prompt("fix the login flow", None, None).await,
        Err(OptimizeError::OutputTooLong {
            original: "fix the login flow".to_owned(),
        })
    );
    assert_eq!(recorded_calls(&log).len(), 2, "只重试一次");
}

#[test]
fn the_default_timeout_is_the_design_value() {
    assert_eq!(PromptOptimizerConfig::default().timeout_ms, 30_000);
}

#[tokio::test]
async fn the_rewrite_asks_the_model_not_to_think() {
    let (api, log) = small_model(Reply::Text("Clearer rewrite."));

    api.optimize_prompt("fix the login flow", None, None)
        .await
        .unwrap();

    assert_eq!(
        recorded_calls(&log)[0].thinking,
        Some(false),
        "改写调用要求模型关闭思考"
    );
}

#[tokio::test]
async fn a_rejected_thinking_control_falls_back_to_low_effort() {
    // 有的模型不能关闭思考，网关以 Validation 拒绝；改写改用最低推理强度重发。
    let (api, log) = small_model(Reply::Reject {
        times: 1_u32,
        category: ErrorCategory::Validation,
        then: "Clearer rewrite.",
    });

    let text = api
        .optimize_prompt("fix the login flow", None, None)
        .await
        .unwrap();

    assert_eq!(text, "Clearer rewrite.");
    let calls = recorded_calls(&log);
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].thinking, Some(false));
    assert_eq!(calls[1].thinking, None, "第二种控制不再要求关闭思考");
    assert_eq!(calls[1].reasoning_effort.as_deref(), Some("low"));
}

#[tokio::test]
async fn every_rejected_thinking_control_falls_back_to_the_model_defaults() {
    let (api, log) = small_model(Reply::Reject {
        times: 2_u32,
        category: ErrorCategory::Validation,
        then: "Clearer rewrite.",
    });

    let text = api
        .optimize_prompt("fix the login flow", None, None)
        .await
        .unwrap();

    assert_eq!(text, "Clearer rewrite.");
    let calls = recorded_calls(&log);
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[2].thinking, None);
    assert_eq!(calls[2].reasoning_effort, None);
}

#[tokio::test]
async fn other_rejections_are_not_retried_with_another_thinking_control() {
    let (api, log) = small_model(Reply::Reject {
        times: 1_u32,
        category: ErrorCategory::RateLimited,
        then: "unused",
    });

    let error = api
        .optimize_prompt("fix the login flow", None, None)
        .await
        .unwrap_err();

    let OptimizeError::Api { message } = error else {
        panic!("模型失败应映射成 Api 错误");
    };
    assert_eq!(message.as_deref(), Some("model call failed: RateLimited"));
    assert_eq!(
        recorded_calls(&log).len(),
        1,
        "限流等其他失败不换思考控制重试"
    );
}

/// 会话不存在（读不到 cwd）时退回注入值，并记 debug 日志，不中断生成。
#[tokio::test]
async fn an_unknown_session_falls_back_to_the_injected_working_directory() {
    let (api, log) = small_model(Reply::Text("Cleaner."));
    let session_id = SessionId::from("11111111-2222-3333-4444-555555555555");
    let api = api
        .with_session_service(Arc::new(SessionService {
            api: Box::new(FakeSession::new()),
        }))
        .with_working_directory(Some("/injected-fallback".to_owned()));

    api.optimize_prompt("trim the noisy log", None, Some(&session_id))
        .await
        .unwrap();

    let calls = recorded_calls(&log);
    let prompt = prompt_of(&calls[0]);
    assert!(
        prompt.contains("<available_context>\n/injected-fallback\n</available_context>"),
        "回退到注入值：{prompt}"
    );
}
