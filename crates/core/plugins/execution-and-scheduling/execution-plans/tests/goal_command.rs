//! `/goal` 命令的集成测试入口：参数的解析，以及每种写法执行之后的结果。

#[path = "support/mod.rs"]
mod support;

use agent_runtime_contracts::execution_and_scheduling::{AgentError, AgentId, AgentOptions};
use codeagent_plugin_execution_plans::goal::command::{
    GoalCommand, NO_PENDING, NO_SESSION, OPTIONS_CONFLICT, Parsed, RUNTIME_UNAVAILABLE,
    STORE_FAILED, SUBMIT_FAILED, USAGE, execute, parse, parse_token_budget,
};
use codeagent_plugin_execution_plans::goal::state::GoalStatus;
use skill_command_contracts::{
    SlashCommandContext, SlashCommandError, SlashCommandHandler, SlashCommandResult,
};
use support::{FakeRuntime, FakeSession, Harness, sample_goal, sample_goal_with_status};

// ---------------------------------------------------------------------------
// 解析
// ---------------------------------------------------------------------------

#[test]
fn show_has_three_spellings() {
    for text in ["", "  ", "show", "status"] {
        assert_eq!(parse(text), Ok(Parsed::Show), "{text:?}");
    }
}

#[test]
fn an_objective_creates_or_confirms_a_goal() {
    let cases = [
        ("完成迁移", None, false),
        ("--tokens 100k 完成迁移", Some(100_000), false),
        ("--confirm 完成迁移", None, true),
        ("--confirm --tokens 1.5m 完成迁移", Some(1_500_000), true),
        ("--tokens 1.5m --confirm 完成迁移", Some(1_500_000), true),
    ];
    for (text, token_budget, confirmed) in cases {
        assert_eq!(
            parse(text),
            Ok(Parsed::Set {
                objective: "完成迁移".into(),
                token_budget,
                confirmed,
            }),
            "{text:?}"
        );
    }
}

#[test]
fn budget_is_set_and_cleared() {
    assert_eq!(
        parse("budget 200k"),
        Ok(Parsed::Budget {
            token_budget: Some(200_000),
        })
    );
    assert_eq!(
        parse("budget clear"),
        Ok(Parsed::Budget { token_budget: None })
    );
}

#[test]
fn control_commands_reject_extra_arguments() {
    for text in ["pause", "resume", "clear"] {
        assert_eq!(
            parse(text).unwrap(),
            match text {
                "pause" => Parsed::Pause,
                "resume" => Parsed::Resume,
                _ => Parsed::Clear,
            },
            "{text:?}"
        );
        let error = parse(&format!("{text} now")).unwrap_err();
        assert!(error.contains("/goal"), "{text:?} -> {error}");
    }
}

#[test]
fn malformed_input_is_rejected_with_the_usage_text() {
    for text in [
        "--confirm",
        "--tokens 100k",
        "--tokens -5 目标",
        "--unknown 目标",
        "budget",
        "budget abc",
        "show extra",
    ] {
        let error = parse(text).unwrap_err();
        assert!(error.contains("/goal"), "{text:?} -> {error}");
    }
}

#[test]
fn token_budget_spellings() {
    assert_eq!(parse_token_budget("100k"), Some(100_000));
    assert_eq!(parse_token_budget("1.5m"), Some(1_500_000));
    assert_eq!(parse_token_budget("2K"), Some(2_000));
    assert_eq!(parse_token_budget("500"), Some(500));
    assert_eq!(parse_token_budget("+5"), None);
    assert_eq!(parse_token_budget("-5"), None);
    assert_eq!(parse_token_budget("5x"), None);
    assert_eq!(parse_token_budget("0"), None);
    assert_eq!(parse_token_budget("k"), None);
}

#[test]
fn a_budget_that_is_not_a_whole_number_of_tokens_is_rejected() {
    assert_eq!(parse_token_budget("0.5"), None);
    assert_eq!(parse_token_budget("1.234567890123456789m"), None);
    // `1.5k` 是 1500 个 token，是一个整数；`0.0001k` 不是。
    assert_eq!(parse_token_budget("1.5k"), Some(1_500));
    assert_eq!(parse_token_budget("0.0001k"), None);
}

#[test]
fn a_token_budget_may_be_given_twice_only_as_an_error() {
    let error = parse("--tokens 100k --tokens 200k 目标").unwrap_err();
    assert!(error.contains("/goal"));
}

#[test]
fn an_option_may_follow_another_option() {
    // 读过一个选项之后，下一个选项前面有空白。
    assert_eq!(
        parse("--tokens 100k --confirm 目标"),
        Ok(Parsed::Set {
            objective: "目标".into(),
            token_budget: Some(100_000),
            confirmed: true,
        })
    );
    assert_eq!(
        parse("  --confirm   --tokens  2k   目标  "),
        Ok(Parsed::Set {
            objective: "目标".into(),
            token_budget: Some(2_000),
            confirmed: true,
        })
    );
}

#[test]
fn the_words_reserved_for_commands_cannot_start_an_objective() {
    // 这些词是命令的第一个词：后面带别的内容时写法不对，不能当成目标文本。
    for text in [
        "show extra",
        "status extra",
        "pause now",
        "resume now",
        "clear now",
        "budget",
        "budget abc",
    ] {
        let error = parse(text).unwrap_err();
        assert!(error.contains("/goal"), "{text:?} -> {error}");
    }
}

#[test]
fn words_that_merely_contain_a_reserved_word_are_objectives() {
    // 保留词必须是一个完整的词。
    for text in ["完成 budget 的核对", "budgets", "clearly 完成迁移"] {
        assert_eq!(
            parse(text),
            Ok(Parsed::Set {
                objective: text.into(),
                token_budget: None,
                confirmed: false,
            }),
            "{text:?}"
        );
    }
}

#[test]
fn an_objective_keeps_its_inner_whitespace() {
    assert_eq!(
        parse("  把 X 迁移到 Y   并跑通测试  "),
        Ok(Parsed::Set {
            objective: "把 X 迁移到 Y   并跑通测试".into(),
            token_budget: None,
            confirmed: false,
        })
    );
}

#[test]
fn the_usage_text_lists_the_ten_spellings() {
    for spelling in [
        "/goal",
        "/goal show",
        "/goal status",
        "/goal <目标文本>",
        "/goal --tokens <预算> <目标文本>",
        "/goal --confirm <目标文本>",
        "/goal --confirm --tokens <预算> <目标文本>",
        "/goal budget <预算>",
        "/goal budget clear",
        "/goal pause",
        "/goal resume",
        "/goal clear",
    ] {
        assert!(
            USAGE.contains(spelling),
            "the usage text does not mention {spelling}"
        );
    }
}

#[test]
fn the_fixed_answers_are_the_ones_the_design_specifies() {
    assert_eq!(NO_PENDING, "No pending goal replacement to confirm.");
    assert_eq!(NO_SESSION, "目标只在持久化会话里可用。");
}

// ---------------------------------------------------------------------------
// 执行
// ---------------------------------------------------------------------------

fn set(objective: &str, token_budget: Option<u64>, confirmed: bool) -> Parsed {
    Parsed::Set {
        objective: objective.into(),
        token_budget,
        confirmed,
    }
}

#[tokio::test]
async fn creating_a_goal_submits_the_objective_and_a_muted_context_attachment() {
    let session = FakeSession::new();
    let harness = Harness::new()
        .with_session(session.clone().service())
        .with_runtime(FakeRuntime::new())
        .await;
    let text = execute(
        &harness.service(),
        Some(&"s".into()),
        set("迁移到 Y", None, false),
    )
    .await
    .unwrap();
    assert!(text.contains("迁移到 Y"));
    let submitted = harness.submitted();
    assert_eq!(submitted.len(), 1);
    let request = &submitted[0];
    assert_eq!(request.prompt.text, "迁移到 Y");
    assert_eq!(request.is_mute, Some(true));
    assert_eq!(request.steer, Some(false));
    assert_eq!(
        request.agent_options,
        AgentOptions::new(AgentId::new("s"), "main")
    );
    let messages = session.messages_of(&"s".into());
    let context = messages
        .iter()
        .find_map(|message| match message {
            context_management_contracts::session::Message::Attachment(attachment)
                if attachment.subtype == "goal_context" =>
            {
                Some(attachment.clone())
            }
            _ => None,
        })
        .expect("the goal context attachment is persisted");
    assert!(context.head.is_mute, "the context attachment is not broadcast");
    let text = context.content.as_str().expect("the context is text");
    assert!(text.contains("<goal_objective>"));
    assert!(text.contains("目标运行规则"));
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Active);
}

#[tokio::test]
async fn a_replacement_request_submits_nothing_and_shows_the_confirmation_command() {
    let harness = Harness::new()
        .with_goal(sample_goal())
        .with_runtime(FakeRuntime::new())
        .await;
    let text = execute(
        &harness.service(),
        Some(&"s".into()),
        set("新目标", None, false),
    )
    .await
    .unwrap();
    assert!(text.contains("/goal --confirm 新目标"));
    assert_eq!(harness.submitted().len(), 0);
}

#[tokio::test]
async fn a_confirmed_replacement_replaces_the_goal_and_submits_a_continuation_message() {
    let harness = Harness::new()
        .with_goal(sample_goal())
        .with_runtime(FakeRuntime::new())
        .await;
    let service = harness.service();
    execute(&service, Some(&"s".into()), set("新目标", None, false))
        .await
        .unwrap();
    execute(&service, Some(&"s".into()), set("新目标", None, true))
        .await
        .unwrap();
    assert_eq!(harness.goal().await.unwrap().objective, "新目标");
    assert_eq!(harness.submitted().len(), 1);
}

#[tokio::test]
async fn confirming_without_a_pending_replacement_changes_nothing() {
    let harness = Harness::new().with_runtime(FakeRuntime::new()).await;
    let error = execute(
        &harness.service(),
        Some(&"s".into()),
        set("新目标", None, true),
    )
    .await
    .unwrap_err();
    assert_eq!(error, NO_PENDING);
    assert!(harness.goal().await.is_none());
    assert_eq!(harness.submitted().len(), 0);
}

#[tokio::test]
async fn confirming_a_different_objective_than_the_pending_one_changes_nothing() {
    let harness = Harness::new()
        .with_goal(sample_goal())
        .with_runtime(FakeRuntime::new())
        .await;
    let service = harness.service();
    execute(&service, Some(&"s".into()), set("新目标", None, false))
        .await
        .unwrap();
    let error = execute(&service, Some(&"s".into()), set("另一个目标", None, true))
        .await
        .unwrap_err();
    assert_eq!(error, NO_PENDING);
    assert_eq!(harness.goal().await.unwrap().objective, "迁移到 Y");
    assert_eq!(harness.submitted().len(), 0);
}

#[tokio::test]
async fn resuming_a_paused_goal_submits_a_continuation_message() {
    let harness = Harness::new()
        .with_goal(sample_goal_with_status(GoalStatus::Paused))
        .with_runtime(FakeRuntime::new())
        .await;
    execute(&harness.service(), Some(&"s".into()), Parsed::Resume)
        .await
        .unwrap();
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Active);
    assert_eq!(harness.submitted().len(), 1);
}

#[tokio::test]
async fn pausing_a_goal_submits_nothing() {
    let harness = Harness::new()
        .with_goal(sample_goal())
        .with_runtime(FakeRuntime::new())
        .await;
    execute(&harness.service(), Some(&"s".into()), Parsed::Pause)
        .await
        .unwrap();
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Paused);
    assert_eq!(harness.submitted().len(), 0);
}

#[tokio::test]
async fn raising_the_budget_of_a_budget_limited_goal_submits_a_continuation_message() {
    // 预算触顶的目标：已用 token 不少于预算。
    let mut limited = sample_goal_with_status(GoalStatus::BudgetLimited);
    limited.tokens_used = 1_000;
    let harness = Harness::new()
        .with_goal(limited)
        .with_runtime(FakeRuntime::new())
        .await;
    execute(
        &harness.service(),
        Some(&"s".into()),
        Parsed::Budget {
            token_budget: Some(500_000),
        },
    )
    .await
    .unwrap();
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Active);
    assert_eq!(harness.submitted().len(), 1);
}

#[tokio::test]
async fn clearing_the_budget_of_a_budget_limited_goal_submits_a_continuation_message() {
    let mut limited = sample_goal_with_status(GoalStatus::BudgetLimited);
    limited.tokens_used = 1_000;
    let harness = Harness::new()
        .with_goal(limited)
        .with_runtime(FakeRuntime::new())
        .await;
    execute(
        &harness.service(),
        Some(&"s".into()),
        Parsed::Budget { token_budget: None },
    )
    .await
    .unwrap();
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Active);
    assert_eq!(harness.submitted().len(), 1);
}

#[tokio::test]
async fn changing_the_budget_of_an_active_goal_submits_nothing() {
    let harness = Harness::new()
        .with_goal(sample_goal())
        .with_runtime(FakeRuntime::new())
        .await;
    execute(
        &harness.service(),
        Some(&"s".into()),
        Parsed::Budget {
            token_budget: Some(200_000),
        },
    )
    .await
    .unwrap();
    assert_eq!(harness.goal().await.unwrap().token_budget, Some(200_000));
    assert_eq!(harness.submitted().len(), 0);
}

#[tokio::test]
async fn a_budget_that_does_not_raise_a_budget_limited_goal_changes_nothing() {
    let mut limited = sample_goal_with_status(GoalStatus::BudgetLimited);
    limited.tokens_used = 1_000;
    let harness = Harness::new()
        .with_goal(limited)
        .with_runtime(FakeRuntime::new())
        .await;
    let text = execute(
        &harness.service(),
        Some(&"s".into()),
        Parsed::Budget {
            token_budget: Some(500),
        },
    )
    .await
    .unwrap();
    assert!(text.contains("预算"));
    assert_eq!(
        harness.goal().await.unwrap().status,
        GoalStatus::BudgetLimited
    );
    assert_eq!(harness.submitted().len(), 0);
}

#[tokio::test]
async fn clearing_the_goal_submits_nothing() {
    let harness = Harness::new()
        .with_goal(sample_goal())
        .with_runtime(FakeRuntime::new())
        .await;
    execute(&harness.service(), Some(&"s".into()), Parsed::Clear)
        .await
        .unwrap();
    assert!(harness.goal().await.is_none());
    assert_eq!(harness.submitted().len(), 0);
}

#[tokio::test]
async fn without_a_session_the_command_explains_that_goals_need_a_persistent_session() {
    let harness = Harness::new().with_runtime(FakeRuntime::new()).await;
    let text = execute(&harness.service(), None, Parsed::Show)
        .await
        .unwrap();
    assert_eq!(text, NO_SESSION);
    assert_eq!(harness.submitted().len(), 0);
}

#[tokio::test]
async fn pausing_a_goal_that_is_not_active_explains_why() {
    let harness = Harness::new()
        .with_goal(sample_goal_with_status(GoalStatus::Paused))
        .await;
    let text = execute(&harness.service(), Some(&"s".into()), Parsed::Pause)
        .await
        .unwrap();
    assert!(text.contains("只有进行中的目标可以暂停"));
}

#[tokio::test]
async fn every_rejected_operation_is_a_sentence_not_an_error_and_changes_nothing() {
    let harness = Harness::new()
        .with_goal(sample_goal_with_status(GoalStatus::Active))
        .await;
    let service = harness.service();
    // 恢复一个进行中的目标：状态不符合要求。
    let text = execute(&service, Some(&"s".into()), Parsed::Resume)
        .await
        .unwrap();
    assert!(text.contains("只有已暂停的目标可以恢复"));
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Active);

    // 没有目标的会话：暂停和恢复说明没有目标。
    let empty = Harness::new().await;
    for parsed in [Parsed::Pause, Parsed::Resume] {
        let text = execute(&empty.service(), Some(&"s".into()), parsed)
            .await
            .unwrap();
        assert_eq!(text, "会话里没有目标。");
    }
}

#[tokio::test]
async fn setting_a_budget_without_a_goal_explains_that_there_is_no_goal() {
    let harness = Harness::new().await;
    let text = execute(
        &harness.service(),
        Some(&"s".into()),
        Parsed::Budget {
            token_budget: Some(1_000),
        },
    )
    .await
    .unwrap();
    assert_eq!(text, "会话里没有目标。");
}

#[tokio::test]
async fn a_goal_that_is_budget_limited_cannot_be_resumed_before_its_budget_is_raised() {
    // 预算触顶的目标：已用 token 不少于预算，所以直接恢复不会被接受。
    let mut limited = sample_goal_with_status(GoalStatus::BudgetLimited);
    limited.tokens_used = 1_000;
    let harness = Harness::new().with_goal(limited).await;
    let text = execute(&harness.service(), Some(&"s".into()), Parsed::Resume)
        .await
        .unwrap();
    assert!(text.contains("预算"), "{text}");
    assert_eq!(
        harness.goal().await.unwrap().status,
        GoalStatus::BudgetLimited
    );
}

#[tokio::test]
async fn an_empty_objective_explains_why_and_creates_no_goal() {
    let harness = Harness::new().await;
    let text = execute(
        &harness.service(),
        Some(&"s".into()),
        set("   ", None, false),
    )
    .await
    .unwrap();
    assert!(text.contains("不能为空"), "{text}");
    assert!(harness.goal().await.is_none());
}

#[tokio::test]
async fn submitting_marks_the_goal_as_activated() {
    let harness = Harness::new().with_runtime(FakeRuntime::new()).await;
    assert!(!harness.service().is_activated(&"s".into()));
    execute(
        &harness.service(),
        Some(&"s".into()),
        set("迁移到 Y", None, false),
    )
    .await
    .unwrap();
    assert!(harness.service().is_activated(&"s".into()));
}

#[tokio::test]
async fn without_a_runtime_the_goal_is_created_and_the_answer_says_that_no_run_started() {
    let harness = Harness::new().await;
    let text = execute(
        &harness.service(),
        Some(&"s".into()),
        set("迁移到 Y", None, false),
    )
    .await
    .unwrap();
    // 先说目标已经保存，再说运行没有启动和原因。
    assert_eq!(
        text,
        format!("目标已创建：迁移到 Y，但没有启动运行：{RUNTIME_UNAVAILABLE}")
    );
    assert_eq!(
        harness.goal().await.expect("the goal is kept").objective,
        "迁移到 Y"
    );
}

#[tokio::test]
async fn an_options_conflict_keeps_the_goal_and_says_why_no_run_started() {
    // Runtime 核对两项身份：实例标识，以及请求声明了的父代理标识。它们与会话已有的实例不一致
    // 时，Runtime 拒绝受理这条输入。
    let runtime = FakeRuntime::new();
    runtime.reject_next_submissions(1, AgentError::AgentOptionsConflict);
    let harness = Harness::new().with_runtime(runtime).await;
    let text = execute(
        &harness.service(),
        Some(&"s".into()),
        set("迁移到 Y", None, false),
    )
    .await
    .unwrap();
    assert_eq!(
        text,
        format!("目标已创建：迁移到 Y，但没有启动运行：{OPTIONS_CONFLICT}")
    );
    assert_eq!(
        harness.goal().await.expect("the goal is kept").objective,
        "迁移到 Y"
    );
}

#[tokio::test]
async fn a_goal_cleared_before_the_run_is_submitted_is_reported_as_cleared() {
    // 目标写入成功之后、提交输入之前，目标在另一个入口被清除。这时读写是成功的，只是没有
    // 可以提交的运行：回答要说清楚这一点，不能说成读写失败。
    let meta = support::FakeSessionMeta::new();
    // 写入成功后的回读核对照常通过（放行 1 次）；之后业务接口为提交输入读取目标时，目标已经
    // 被清除了。
    meta.remove_after_next_write(1);
    let harness = Harness::new()
        .with_meta(meta)
        .with_runtime(FakeRuntime::new())
        .await;
    let text = execute(
        &harness.service(),
        Some(&"s".into()),
        set("迁移到 Y", None, false),
    )
    .await
    .unwrap();
    assert_eq!(
        text,
        "目标已创建：迁移到 Y，但没有启动运行：目标刚刚被删除。"
    );
    assert!(harness.goal().await.is_none(), "the goal was cleared");
    assert_eq!(harness.submitted().len(), 0);
}

#[tokio::test]
async fn another_rejected_submission_is_reported_and_keeps_the_goal() {
    let runtime = FakeRuntime::new();
    runtime.reject_next_submissions(1, AgentError::SessionNotFound);
    let harness = Harness::new().with_runtime(runtime).await;
    let text = execute(
        &harness.service(),
        Some(&"s".into()),
        set("迁移到 Y", None, false),
    )
    .await
    .unwrap();
    assert_eq!(
        text,
        format!("目标已创建：迁移到 Y，但没有启动运行：{SUBMIT_FAILED}")
    );
    assert_eq!(
        harness.goal().await.expect("the goal is kept").objective,
        "迁移到 Y"
    );
}

#[tokio::test]
async fn a_run_that_starts_is_announced_after_what_was_saved() {
    let harness = Harness::new().with_runtime(FakeRuntime::new()).await;
    let text = execute(
        &harness.service(),
        Some(&"s".into()),
        set("迁移到 Y", None, false),
    )
    .await
    .unwrap();
    assert_eq!(text, "目标已创建：迁移到 Y，已启动一次运行。");
    assert_eq!(harness.submitted().len(), 1);
}

#[tokio::test]
async fn a_write_that_fails_is_reported_and_creates_no_goal() {
    let meta = support::FakeSessionMeta::new();
    meta.refuse_writes();
    let harness = Harness::new().with_meta(meta).await;
    let error = execute(
        &harness.service(),
        Some(&"s".into()),
        set("迁移到 Y", None, false),
    )
    .await
    .expect_err("a goal that was not saved is reported as a failure");
    assert_eq!(error, STORE_FAILED);
    assert!(harness.goal().await.is_none());
}

#[tokio::test]
async fn a_read_that_fails_is_reported_instead_of_showing_no_goal() {
    // 元数据里的目标读不出来：查看目标不能把它说成“没有目标”。
    let meta = support::FakeSessionMeta::new();
    meta.insert("goal", "thread_goal", serde_json::json!({"not": "a goal"}));
    let harness = Harness::new().with_meta(meta).await;
    let error = execute(&harness.service(), Some(&"s".into()), Parsed::Show)
        .await
        .expect_err("an unreadable goal is reported as a failure");
    assert_eq!(error, STORE_FAILED);
}

#[tokio::test]
async fn submitting_the_same_objective_again_resumes_a_paused_goal_and_starts_a_run() {
    // 业务接口让暂停的目标在重新提交同一文本后回到进行中：这等于一次恢复，需要启动运行。
    let harness = Harness::new()
        .with_goal(sample_goal_with_status(GoalStatus::Paused))
        .with_runtime(FakeRuntime::new())
        .await;
    execute(
        &harness.service(),
        Some(&"s".into()),
        set("迁移到 Y", None, false),
    )
    .await
    .unwrap();
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Active);
    assert_eq!(harness.submitted().len(), 1);
}

#[tokio::test]
async fn submitting_the_same_objective_again_on_an_active_goal_starts_no_run() {
    let harness = Harness::new()
        .with_goal(sample_goal())
        .with_runtime(FakeRuntime::new())
        .await;
    execute(
        &harness.service(),
        Some(&"s".into()),
        set("迁移到 Y", Some(2_000), false),
    )
    .await
    .unwrap();
    assert_eq!(harness.goal().await.unwrap().token_budget, Some(2_000));
    assert_eq!(harness.submitted().len(), 0);
}

// ---------------------------------------------------------------------------
// 预算与不带 `--tokens` 的提交
// ---------------------------------------------------------------------------

/// 经 `/goal` 命令执行一条命令行，返回它给用户的回答。
async fn run_command(harness: &Harness, raw_args: &str) -> String {
    let command = GoalCommand::new(harness.service());
    let SlashCommandResult::Text(text) = command
        .execute(raw_args, &context(Some("s")))
        .await
        .expect("the command succeeds")
    else {
        panic!("the goal command answers with text");
    };
    text
}

#[tokio::test]
async fn resubmitting_the_same_objective_without_a_budget_keeps_the_current_budget() {
    // 用户重新提交同一段目标文本，通常是想继续推进这个目标。没有写 `--tokens` 表示不改动预算，
    // 不能把之前设的预算清掉。
    let harness = Harness::new().with_goal(sample_goal()).await;
    run_command(&harness, "迁移到 Y").await;
    assert_eq!(
        harness.goal().await.unwrap().token_budget,
        Some(1_000),
        "resubmitting the objective without --tokens keeps the budget"
    );
}

#[tokio::test]
async fn resubmitting_the_same_objective_with_a_budget_replaces_the_budget() {
    // 带了 `--tokens` 就按给出的预算设置。
    let harness = Harness::new().with_goal(sample_goal()).await;
    run_command(&harness, "--tokens 2k 迁移到 Y").await;
    assert_eq!(harness.goal().await.unwrap().token_budget, Some(2_000));
}

#[tokio::test]
async fn clearing_the_budget_needs_the_budget_command() {
    // 要清除预算，用专门的写法。
    let harness = Harness::new().with_goal(sample_goal()).await;
    run_command(&harness, "budget clear").await;
    assert!(harness.goal().await.unwrap().token_budget.is_none());
}

#[tokio::test]
async fn a_new_goal_without_a_budget_has_none() {
    // 新建目标时没有可以沿用的预算：不带 `--tokens` 就是没有预算。
    let harness = Harness::new().await;
    run_command(&harness, "迁移到 Y").await;
    assert!(harness.goal().await.unwrap().token_budget.is_none());
}

#[tokio::test]
async fn a_replacement_requested_without_a_budget_is_confirmed_without_one() {
    // 请求替换时不带 `--tokens`，新目标就没有预算。确认时的命令必须与提示里的确认命令一致，
    // 所以这里不带预算不能沿用旧目标的预算：待替换记录里记下的就是“没有预算”。
    let harness = Harness::new()
        .with_goal(sample_goal())
        .with_runtime(FakeRuntime::new())
        .await;
    let prompt = run_command(&harness, "新目标").await;
    assert!(
        prompt.contains("To confirm replacement, run: /goal --confirm 新目标"),
        "{prompt}"
    );
    // 旧目标不受这次请求影响，预算还在。
    assert_eq!(harness.goal().await.unwrap().token_budget, Some(1_000));
    run_command(&harness, "--confirm 新目标").await;
    let goal = harness.goal().await.expect("the goal is replaced");
    assert_eq!(goal.objective, "新目标");
    assert!(
        goal.token_budget.is_none(),
        "the replacement was requested without a budget"
    );
}

#[tokio::test]
async fn a_goal_that_had_no_budget_gets_one_only_when_it_is_given() {
    // 现有目标没有预算时，重新提交相同的文本不会凭空产生预算。
    let mut unbudgeted = sample_goal();
    unbudgeted.token_budget = None;
    let harness = Harness::new().with_goal(unbudgeted).await;
    run_command(&harness, "--tokens 3k 迁移到 Y").await;
    assert_eq!(harness.goal().await.unwrap().token_budget, Some(3_000));
}

#[tokio::test]
async fn a_completed_goal_is_not_updated_so_its_budget_is_not_carried_over() {
    // 现有目标已经完成：重新提交相同的文本是新建一个目标，不是更新它。新目标不带 `--tokens`
    // 就没有预算，不沿用已完成的那个目标的预算。
    let mut complete = sample_goal_with_status(GoalStatus::Complete);
    complete.token_budget = Some(1_000);
    let harness = Harness::new().with_goal(complete).await;
    run_command(&harness, "迁移到 Y").await;
    let goal = harness.goal().await.expect("a new goal is created");
    assert_ne!(goal.goal_id, "g1");
    assert!(goal.token_budget.is_none());
    assert_eq!(goal.status, GoalStatus::Active);
}

#[tokio::test]
async fn an_unreadable_goal_is_reported_when_the_objective_is_submitted() {
    // 读不出当前目标时如实报告读写失败：把它当成“没有目标”会让一次本该是更新的提交变成新建。
    let meta = support::FakeSessionMeta::new();
    meta.insert("goal", "thread_goal", serde_json::json!({"not": "a goal"}));
    let harness = Harness::new().with_meta(meta).await;
    let error = execute(
        &harness.service(),
        Some(&"s".into()),
        set("迁移到 Y", None, false),
    )
    .await
    .expect_err("an unreadable goal is reported as a failure");
    assert_eq!(error, STORE_FAILED);
}

// ---------------------------------------------------------------------------
// 斜杠命令适配
// ---------------------------------------------------------------------------

fn context(session_id: Option<&str>) -> SlashCommandContext<'_> {
    SlashCommandContext {
        session_id,
        directory: None,
        cancellation: core_contracts::CancellationToken::new(),
    }
}

#[tokio::test]
async fn the_command_shows_the_goal_status_text() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    let command = GoalCommand::new(harness.service());
    let SlashCommandResult::Text(text) = command
        .execute("status", &context(Some("s")))
        .await
        .expect("the command succeeds")
    else {
        panic!("the goal command answers with text");
    };
    assert!(text.contains("目标文本：迁移到 Y"));
}

#[tokio::test]
async fn the_command_answers_without_a_session_before_reading_or_writing_anything() {
    let harness = Harness::new().await;
    let command = GoalCommand::new(harness.service());
    let SlashCommandResult::Text(text) = command
        .execute("pause", &context(None))
        .await
        .expect("the command succeeds")
    else {
        panic!("the goal command answers with text");
    };
    assert_eq!(text, NO_SESSION);
}

#[tokio::test]
async fn the_command_reports_malformed_arguments_as_an_invalid_argument() {
    let harness = Harness::new().await;
    let command = GoalCommand::new(harness.service());
    let error = command
        .execute("--tokens", &context(Some("s")))
        .await
        .expect_err("the arguments are rejected");
    assert!(matches!(error, SlashCommandError::InvalidArgument(name, _) if name == "goal"));
}

#[tokio::test]
async fn the_command_reports_a_goal_that_was_not_saved_as_a_failure() {
    // 写入失败与“操作对当前状态不成立”不同：目标没有改动，调用方需要知道这次操作失败了。
    let meta = support::FakeSessionMeta::new();
    meta.refuse_writes();
    let harness = Harness::new().with_meta(meta).await;
    let command = GoalCommand::new(harness.service());
    let error = command
        .execute("迁移到 Y", &context(Some("s")))
        .await
        .expect_err("a goal that was not saved is a failure");
    assert!(
        matches!(&error, SlashCommandError::Failed(name, text) if name == "goal" && text == STORE_FAILED),
        "{error}"
    );
}

#[tokio::test]
async fn the_command_answers_no_pending_replacement_as_text() {
    let harness = Harness::new().await;
    let command = GoalCommand::new(harness.service());
    let SlashCommandResult::Text(text) = command
        .execute("--confirm 新目标", &context(Some("s")))
        .await
        .expect("confirming without a pending replacement is not a failure of the command")
    else {
        panic!("the goal command answers with text");
    };
    assert_eq!(text, NO_PENDING);
}
