//! goal 评估器的测试入口（第一部分：解析模型输出、三个纯函数和熔断判定）。
//!
//! 评估器与暂停验证器的调用在同一个测试目标的第二部分（`ModelGoalEvaluator`）；模型适配器的
//! 真实调用链在 `goal_model_text.rs`。

#[path = "support/mod.rs"]
mod support;

use codeagent_plugin_execution_plans::goal::evaluation::{
    EvalError, PauseVerdict, Verdict, parse_pause_verdict, parse_verdict,
};

// ---------------------------------------------------------------------------
// 解析模型输出（设计 7.2.4 节）
// ---------------------------------------------------------------------------

#[test]
fn a_json_verdict_is_parsed() {
    let parsed = parse_verdict(r#"{"verdict":"not_satisfied","reason":"测试未通过"}"#).unwrap();
    assert_eq!(parsed.verdict, Verdict::NotSatisfied);
    assert_eq!(parsed.reason, "测试未通过");
}

#[test]
fn a_verdict_inside_a_markdown_fence_is_parsed() {
    let text = "```json\n{\"verdict\":\"satisfied\",\"reason\":\"都通过了\"}\n```";
    assert_eq!(parse_verdict(text).unwrap().verdict, Verdict::Satisfied);
}

#[test]
fn a_verdict_without_json_is_extracted_with_fallback_patterns() {
    let parsed = parse_verdict("结论：blocked\n理由：需要用户输入凭据").unwrap();
    assert_eq!(parsed.verdict, Verdict::Blocked);
    assert_eq!(parsed.reason, "需要用户输入凭据");
    let parsed = parse_verdict("verdict: needs more work").unwrap();
    assert_eq!(parsed.verdict, Verdict::NotSatisfied);
}

#[test]
fn text_without_a_verdict_is_rejected() {
    assert!(parse_verdict("我认为差不多了").is_none());
    assert!(parse_verdict(r#"{"reason":"ok"}"#).is_none());
}

#[test]
fn an_overlong_reason_is_truncated() {
    let text = format!(
        r#"{{"verdict":"satisfied","reason":"{}"}}"#,
        "长".repeat(3000)
    );
    assert_eq!(parse_verdict(&text).unwrap().reason.chars().count(), 2000);
}

#[test]
fn pause_verdicts_are_parsed_the_same_way() {
    let parsed = parse_pause_verdict(r#"{"verdict":"allow_pause","reason":"需要凭据"}"#).unwrap();
    assert_eq!(parsed.verdict, PauseVerdict::AllowPause);
    let parsed = parse_pause_verdict(r#"{"verdict":"continue","reason":"还能继续"}"#).unwrap();
    assert_eq!(parsed.verdict, PauseVerdict::Continue);
    assert!(parse_pause_verdict(r#"{"verdict":"paused"}"#).is_none());
}

// 以下是简报的测试没有覆盖的情况。

#[test]
fn a_verdict_in_prose_that_is_not_a_standard_value_is_the_conservative_one() {
    // 自由文本里给出了结论，但不是约定的取值：只有明确写出 satisfied 才算通过，其余都算未通过。
    assert_eq!(
        parse_verdict("verdict: the work is done, mostly")
            .unwrap()
            .verdict,
        Verdict::NotSatisfied
    );
    // 暂停验证同理：只有明确写出 allow_pause 才允许暂停。
    assert_eq!(
        parse_pause_verdict("verdict: looks fine").unwrap().verdict,
        PauseVerdict::Continue
    );
}

#[test]
fn a_json_object_with_a_wrong_verdict_is_not_a_verdict() {
    // 模型按约定的格式回答了，但取值写错。不能把它当成“有结论”，否则写错的取值会被回退提取
    // 当成结论。评估里出现暂停验证的取值（或反过来）同样不算得出结论。
    assert!(parse_verdict(r#"{"verdict":"paused","reason":"x"}"#).is_none());
    assert!(parse_verdict(r#"{"verdict":"allow_pause","reason":"x"}"#).is_none());
    assert!(parse_pause_verdict(r#"{"verdict":"satisfied","reason":"x"}"#).is_none());
    // 缺少理由字段。
    assert!(parse_verdict(r#"{"verdict":"satisfied"}"#).is_none());
}

#[test]
fn a_json_verdict_surrounded_by_prose_or_without_a_fence_language_is_parsed() {
    // 合法的 JSON 对象前后夹着说明文字：取出其中的对象，按 JSON 解析。
    let parsed = parse_verdict(
        "评估结果如下：{\"verdict\":\"blocked\",\"reason\":\"需要凭据\"} 请用户处理。",
    )
    .unwrap();
    assert_eq!(parsed.verdict, Verdict::Blocked);
    assert_eq!(parsed.reason, "需要凭据");
    // 代码块外壳不带语言名。
    assert_eq!(
        parse_verdict("```\n{\"verdict\":\"satisfied\",\"reason\":\"ok\"}\n```")
            .unwrap()
            .verdict,
        Verdict::Satisfied
    );
}

#[test]
fn the_verdict_of_one_call_is_not_accepted_by_the_other() {
    // 评估器的回复里出现 continue 不算评估结论；暂停验证的回复里出现 satisfied 不算暂停结论。
    // 结论取自带标签的那一行，而不是文本里任意位置出现的词。
    assert!(parse_verdict("verdict: continue\nreason: 还能继续").is_none());
    assert!(parse_pause_verdict("verdict: satisfied\nreason: 都通过了").is_none());
}

#[test]
fn a_standard_value_without_a_label_is_not_a_verdict() {
    // 回复里没有 JSON，也没有“结论”或 `verdict` 标签：不到整段文本里找标准取值。自由文本里的
    // 取值分不清肯定和否定，一句话说明“还没达成”的回复里也有 satisfied 这个词。没有结论标签
    // 就算没有结论，按评估失败处理（设计 7.2.5 节）。
    assert!(parse_verdict("The goal is not satisfied yet: tests fail.").is_none());
    assert!(parse_verdict("The work is blocked: credentials are needed.").is_none());
    assert!(parse_verdict("satisfied").is_none());
    // 评估里出现暂停验证的取值同样不算结论。
    assert!(parse_verdict("allow_pause").is_none());
}

#[test]
fn a_standard_value_without_a_label_is_not_a_pause_verdict() {
    // 暂停验证走同一条解析路径：没有结论标签时不采用文本里的取值。否定句里的 allow_pause 不能
    // 被当成允许暂停，否则目标会停在一次不该停的暂停上。
    assert!(parse_pause_verdict("do not allow_pause: the work can go on").is_none());
    assert!(parse_pause_verdict("allow_pause").is_none());
    assert!(parse_pause_verdict("The work continued without pausing.").is_none());
}

#[test]
fn a_standard_value_next_to_a_label_is_matched_as_a_whole_word() {
    // 有结论标签时，紧跟标签的取值必须是完整的一个词：`dissatisfied` 不是标准取值，其中虽然
    // 有 `satisfied` 这几个字母，但取值是整个第一个词。结论按保守的那一个处理（见上面的测试）。
    assert_eq!(
        parse_verdict("verdict: dissatisfied\nreason: tests fail")
            .unwrap()
            .verdict,
        Verdict::NotSatisfied
    );
    assert_eq!(
        parse_pause_verdict("verdict: continued\nreason: the work goes on")
            .unwrap()
            .verdict,
        PauseVerdict::Continue
    );
    // 标签写在句子里也算带标签（设计 7.2.4 节第 3 步）：标签后面是标准取值，就采用它。删掉的
    // 只是没有标签时到整段文本里找取值的那一步。这里标签与取值之间是连接词 is 和引号，取值
    // 后面只有右引号和句号。
    assert_eq!(
        parse_verdict("My verdict is \"satisfied\".")
            .unwrap()
            .verdict,
        Verdict::Satisfied
    );
}

#[test]
fn a_standard_value_that_follows_the_label_directly_is_taken() {
    // 标签与取值之间只允许分隔符（空白、冒号、等号、引号）和连接词（is、为、是）。
    assert_eq!(
        parse_verdict("Verdict is \"satisfied\"").unwrap().verdict,
        Verdict::Satisfied
    );
    assert_eq!(
        parse_verdict("verdict=satisfied").unwrap().verdict,
        Verdict::Satisfied
    );
    assert_eq!(
        parse_verdict("结论：blocked").unwrap().verdict,
        Verdict::Blocked
    );
    // 全角冒号、等号两侧的空白、各种引号。
    assert_eq!(
        parse_verdict("verdict = 'not_satisfied'").unwrap().verdict,
        Verdict::NotSatisfied
    );
    assert_eq!(
        parse_verdict("verdict 为 satisfied").unwrap().verdict,
        Verdict::Satisfied
    );
    assert_eq!(
        parse_verdict("结论 是 “satisfied”").unwrap().verdict,
        Verdict::Satisfied
    );
    // 取值后面只有标点时仍然采用；取值后面跟着别的词时不采用，见 a_positive_value_followed_by_another_word_is_not_taken。
    assert_eq!(
        parse_verdict("verdict: satisfied, because all tests pass")
            .unwrap()
            .verdict,
        Verdict::NotSatisfied
    );
    // 暂停验证的取值同理。
    assert_eq!(
        parse_pause_verdict("verdict: allow_pause, the work cannot go on")
            .unwrap()
            .verdict,
        PauseVerdict::Continue
    );
    assert_eq!(
        parse_pause_verdict("verdict = continue").unwrap().verdict,
        PauseVerdict::Continue
    );
}

#[test]
fn a_positive_value_followed_by_another_word_is_not_taken() {
    // 肯定的取值（评估的 satisfied、暂停验证的 allow_pause）后面跟着别的词时不采用它：取值后面
    // 的文字可能推翻它（`satisfied, but the tests fail`）或者给它加上条件（`satisfied only if …`）。
    // 按“有结论，但不是标准取值”处理，也就是评估未通过、暂停验证不允许暂停。
    for text in [
        "verdict: satisfied, but the tests fail",
        "verdict: satisfied only if all tests pass",
        "verdict: satisfied? No, the tests fail.",
        "verdict: satisfied (all tests pass)",
        "verdict: satisfied. However, two tests still fail.",
        "结论：satisfied，但还有测试没有通过",
        "My verdict is \"satisfied\" because all tests pass.",
    ] {
        assert_eq!(
            parse_verdict(text).unwrap().verdict,
            Verdict::NotSatisfied,
            "{text}"
        );
    }
    for text in [
        "verdict: allow_pause, but the work can continue",
        "verdict: allow_pause only if credentials are needed",
        "verdict: allow_pause unless the user objects",
    ] {
        assert_eq!(
            parse_pause_verdict(text).unwrap().verdict,
            PauseVerdict::Continue,
            "{text}"
        );
    }
}

#[test]
fn a_positive_value_followed_only_by_punctuation_is_taken() {
    // 肯定的取值后面只有行尾、空白、句末或分隔用的标点、右引号、右括号，或者它们的组合时采用它。
    for text in [
        "verdict: satisfied",
        "verdict: satisfied ",
        "verdict: \"satisfied\"",
        "verdict: satisfied.",
        "verdict: satisfied,",
        "verdict: \"satisfied\".",
        "verdict: 'satisfied',",
        "结论：satisfied。",
        "结论：satisfied；",
        "verdict: satisfied；",
        "verdict: “satisfied”，",
        // 右括号在取值后面：取值后面只有右括号，采用。取值后面是左括号加别的词的写法不采用，
        // 见上面的测试。
        "(verdict: satisfied)",
        "verdict: satisfied)",
        "verdict: SATISFIED.",
    ] {
        assert_eq!(
            parse_verdict(text).unwrap().verdict,
            Verdict::Satisfied,
            "{text}"
        );
    }
    for text in [
        "verdict: allow_pause",
        "verdict: \"allow_pause\"",
        "verdict: allow_pause.",
        "verdict: allow_pause,",
        "结论：allow_pause。",
        "(verdict: allow_pause)",
    ] {
        assert_eq!(
            parse_pause_verdict(text).unwrap().verdict,
            PauseVerdict::AllowPause,
            "{text}"
        );
    }
}

#[test]
fn a_negative_value_is_taken_whatever_follows_it() {
    // 否定的取值（评估的 not_satisfied、blocked，暂停验证的 continue）本来就是保守的结论，后面的
    // 文字不会让结果变得更危险，所以不看取值后面是什么。
    for (text, expected) in [
        ("verdict: not_satisfied, tests fail", Verdict::NotSatisfied),
        (
            "verdict: not_satisfied? Yes, all tests pass.",
            Verdict::NotSatisfied,
        ),
        (
            "verdict: blocked? No, the work can go on.",
            Verdict::Blocked,
        ),
        (
            "verdict: blocked, because credentials are needed",
            Verdict::Blocked,
        ),
    ] {
        assert_eq!(parse_verdict(text).unwrap().verdict, expected, "{text}");
    }
    for text in [
        "verdict: continue, the work can go on",
        "verdict: continue? The work cannot go on.",
    ] {
        assert_eq!(
            parse_pause_verdict(text).unwrap().verdict,
            PauseVerdict::Continue,
            "{text}"
        );
    }
}

#[test]
fn a_standard_value_preceded_by_another_word_is_not_taken() {
    // 标签后面有标准取值，但取值前面还有别的词（例如否定词 not）时不采用它：按“有结论，但不是
    // 标准取值”处理。枚举否定词总会漏，所以规则是不看取值前面是什么词，一律不采用。评估按未通过
    // 处理，绝不能因为句子里有 satisfied 就判定目标达成。
    for text in [
        "verdict: not satisfied",
        "verdict: not-satisfied",
        "结论：not satisfied",
        "verdict: no satisfied",
        "verdict: clearly satisfied",
        "verdict: not blocked",
    ] {
        assert_eq!(
            parse_verdict(text).unwrap().verdict,
            Verdict::NotSatisfied,
            "{text}"
        );
    }
    // 标准取值 not_satisfied 是完整的一个词，紧跟标签，采用它。
    assert_eq!(
        parse_verdict("verdict: not_satisfied").unwrap().verdict,
        Verdict::NotSatisfied
    );
    assert_eq!(
        parse_verdict("结论：not_satisfied").unwrap().verdict,
        Verdict::NotSatisfied
    );
}

#[test]
fn a_pause_verdict_preceded_by_another_word_is_not_taken() {
    // 暂停验证同理：取值前面有别的词时不采用。`do not allow_pause` 不能被当成允许暂停。
    for text in [
        "verdict: do not allow_pause",
        "verdict: not allow_pause",
        "verdict: maybe allow_pause",
        "结论：不允许 allow_pause",
    ] {
        assert_eq!(
            parse_pause_verdict(text).unwrap().verdict,
            PauseVerdict::Continue,
            "{text}"
        );
    }
}

#[test]
fn a_label_embedded_in_another_word_is_not_a_label() {
    // 标签前面紧挨着 ASCII 字母或数字时，这次出现只是另一个词的一部分，不算标签：`subverdict`
    // 里的 `verdict` 不是结论标签，回复里因此没有结论，按评估失败处理。
    assert!(parse_verdict("subverdict: satisfied\nreason: 都通过了").is_none());
    assert!(parse_pause_verdict("subverdict: allow_pause\nreason: 需要凭据").is_none());
    // 理由标签同理：`subreason` 不是理由标签。
    let parsed = parse_verdict("verdict: blocked\nsubreason: 需要凭据").unwrap();
    assert_eq!(parsed.reason, "", "`subreason` is not a reason label");
    // 标签在行首，或者前面是标点、空白、引号时照常算标签。合法的 JSON 对象由 JSON 解析得出
    // 结论，不经过标签查找，所以“标签前是引号”要用 JSON 写得不合语法的写法来验证（这里用的是
    // 单引号）。
    assert_eq!(
        parse_verdict("verdict: satisfied").unwrap().verdict,
        Verdict::Satisfied
    );
    assert_eq!(
        parse_verdict("{'verdict':'satisfied','reason':'都通过了'}")
            .unwrap()
            .verdict,
        Verdict::Satisfied
    );
    assert_eq!(
        parse_verdict("(verdict: blocked)").unwrap().verdict,
        Verdict::Blocked
    );
}

#[test]
fn a_label_without_any_content_after_it_gives_no_verdict() {
    // 标签后面只有分隔符，没有任何内容：模型没有给出结论，按“评估失败”处理，不算“有结论但不是
    // 标准取值”。两个标签都没有内容时同样没有结论。
    assert!(parse_verdict("verdict:").is_none());
    assert!(parse_verdict("verdict:\nreason: tests fail").is_none());
    assert!(parse_pause_verdict("verdict:").is_none());
    // 取值是一对空的引号：引号是分隔符，中间没有内容，同样没有给出结论。
    assert!(parse_verdict("verdict: \"\"\n结论：").is_none());
    // 第一个标签后面没有内容时，接着看另一个标签。
    assert_eq!(
        parse_verdict("verdict:\n结论：blocked").unwrap().verdict,
        Verdict::Blocked
    );
    // 标签后面有内容，但不是标准取值（包括不是拉丁字母的词）：有结论，按保守的结论处理。
    assert_eq!(
        parse_verdict("verdict: 已达成").unwrap().verdict,
        Verdict::NotSatisfied
    );
    // 取值是空的引号、另一个标签有内容时，采用另一个标签的结论。
    assert_eq!(
        parse_verdict("verdict: \"\"\n结论：blocked")
            .unwrap()
            .verdict,
        Verdict::Blocked
    );
}

#[test]
fn a_json_object_surrounded_by_prose_keeps_its_verdict() {
    // 合法的 JSON 对象前后夹着说明文字：由 JSON 解析得出结论，不走按写法提取的那一步。
    let parsed = parse_verdict(
        "评估结果如下：{\"verdict\":\"blocked\",\"reason\":\"需要凭据\"} 请用户处理。",
    )
    .unwrap();
    assert_eq!(parsed.verdict, Verdict::Blocked);
    assert_eq!(parsed.reason, "需要凭据");

    // JSON 写得不合语法（这里用的是单引号），才走按写法提取：标签后面紧跟的是
    // `'blocked','reason':'…'`。标签与取值之间的引号和冒号是分隔符，所以取值 blocked 仍然紧跟标签。
    // blocked 是否定取值，不检查它后面的内容，取值后面的逗号和 reason 字段不影响它。要求“紧跟”
    // 之后这条路径必须继续成立。这一条走的是按写法提取，理由取的是 `reason` 之后到行尾的文字。
    let parsed =
        parse_verdict("评估结果如下：{'verdict':'blocked','reason':'需要凭据'} 请用户处理。")
            .unwrap();
    assert_eq!(parsed.verdict, Verdict::Blocked);
    assert_ne!(
        parsed.reason, "需要凭据",
        "this reply is not parsed as JSON"
    );

    // 取值和标签之间只有引号，没有冒号：`"verdict" "satisfied"` 这样的写法里引号也是分隔符。
    // 取值后面只有右引号，所以肯定的取值 satisfied 也采用。
    assert_eq!(
        parse_verdict("\"verdict\" \"satisfied\"").unwrap().verdict,
        Verdict::Satisfied
    );
}

#[test]
fn a_quoted_positive_value_followed_by_another_field_is_taken() {
    // 取值被引号括起来时，右引号就是取值的边界：只看右引号后面。JSON 写得不合语法（这里用的是
    // 单引号）、退回到按写法提取时，右引号后面是另一个键值字段（`,'reason':'都通过了'}`）。这是
    // 对象字面量的结构，不是别的词，所以采用取值。合法的 JSON 不受影响，它由 JSON 解析得出结论。
    for text in [
        "{'verdict':'satisfied','reason':'都通过了'}",
        "{'verdict': 'satisfied', 'reason': 'all tests pass', 'note': 'fine'}",
        "{'verdict':'satisfied'}",
        "评估结果如下：{'verdict':'satisfied','reason':'都通过了'}",
        "{'verdict':“satisfied”,'reason':'都通过了'}",
        "verdict: 'satisfied', 'reason': 'all tests pass'}",
        // 逗号是全角的。
        "{'verdict':'satisfied'，'reason':'都通过了'}",
    ] {
        assert_eq!(
            parse_verdict(text).unwrap().verdict,
            Verdict::Satisfied,
            "{text}"
        );
    }
    for text in [
        "{'verdict':'allow_pause','reason':'需要凭据'}",
        "{'verdict': 'allow_pause', 'reason': 'credentials are needed'}",
    ] {
        assert_eq!(
            parse_pause_verdict(text).unwrap().verdict,
            PauseVerdict::AllowPause,
            "{text}"
        );
    }
}

#[test]
fn a_quoted_positive_value_followed_by_other_words_is_not_taken() {
    // 取值被引号括起来时，右引号后面跟着别的词仍然不采用：取值可能被后面的文字推翻。
    for text in [
        "verdict: \"satisfied\" but the tests fail",
        "verdict: \"satisfied\" \"but the tests fail\"",
        "verdict: \"satisfied\", \"but the tests fail\"",
        "verdict: \"satisfied\", but the tests fail",
        "verdict: \"satisfied\", 'x': 'y' but the tests fail",
        // 右引号后面不是另一个键值字段：引号段里是一段话，后面没有冒号。
        "verdict: \"satisfied\", \"note\" \"but the tests fail\"",
    ] {
        assert_eq!(
            parse_verdict(text).unwrap().verdict,
            Verdict::NotSatisfied,
            "{text}"
        );
    }
    for text in [
        "verdict: \"allow_pause\" but the work can continue",
        "verdict: \"allow_pause\", \"but the work can continue\"",
    ] {
        assert_eq!(
            parse_pause_verdict(text).unwrap().verdict,
            PauseVerdict::Continue,
            "{text}"
        );
    }
}

#[test]
fn a_quoted_positive_value_followed_by_text_outside_quotes_is_not_taken() {
    // 右引号后面剩下来的必须只是对象字面量的结构。引号外面有任何文字都不采用，哪怕它看起来像
    // 是说明或者字段的值。
    for text in [
        // 对象后面跟着说明文字。
        "评估结果如下：{'verdict':'satisfied','reason':'都通过了'} 请查看。",
        "{'verdict':'satisfied','reason':'都通过了'} but the tests fail",
        // 字段的值没有加引号。
        "{'verdict':'satisfied','reason': 需要凭据}",
        "{'verdict':'satisfied','confidence':0.9}",
        // 字段的值是数组。
        "{'verdict':'satisfied','reason':['a','b']}",
        // 键是空串，或者字段的值后面又多了一个冒号：都不是一个完整的字段。
        "verdict: \"satisfied\" , \"\" : \"but the tests fail\"",
        "verdict: \"satisfied\", \"a\" : \"b\" : \"c\"",
        // 引号没有闭合。
        "verdict: \"satisfied, but the tests fail",
    ] {
        assert_eq!(
            parse_verdict(text).unwrap().verdict,
            Verdict::NotSatisfied,
            "{text}"
        );
    }
}

#[test]
fn an_unquoted_positive_value_followed_by_another_word_is_not_taken_even_in_an_object() {
    // 取值没有被引号括起来时，右引号不是它的边界，按“取值后面只能有标点”处理：即使后面的内容
    // 是对象字面量的结构，也不采用。
    for text in [
        "{verdict: satisfied, reason: all tests pass}",
        "verdict=satisfied reason=all tests pass",
    ] {
        assert_eq!(
            parse_verdict(text).unwrap().verdict,
            Verdict::NotSatisfied,
            "{text}"
        );
    }
}

#[test]
fn a_reason_label_with_only_a_colon_is_skipped() {
    // 前一个理由标签后面只有冒号，理由在下一个理由标签之后：取后一个标签的内容。只看第一个
    // “后面有文字”的标签会把理由弄丢，而理由要显示给用户，也要放进续推消息。
    let parsed = parse_verdict("结论：blocked\n理由：\nreason: 需要凭据").unwrap();
    assert_eq!(parsed.verdict, Verdict::Blocked);
    assert_eq!(parsed.reason, "需要凭据");
    // 两个标签的顺序反过来也是一样。
    let parsed = parse_verdict("verdict: not_satisfied\nreason:\n理由：测试尚未通过").unwrap();
    assert_eq!(parsed.verdict, Verdict::NotSatisfied);
    assert_eq!(parsed.reason, "测试尚未通过");
    // 所有的理由标签后面都只有冒号时，理由为空。
    let parsed = parse_verdict("verdict: not_satisfied\n理由：\nreason:").unwrap();
    assert_eq!(parsed.reason, "");
}

// ---------------------------------------------------------------------------
// 三个纯函数与熔断判定（设计 5.3 节、7.2.3 节、7.3.4 节、7.5 节）
// ---------------------------------------------------------------------------

use codeagent_plugin_execution_plans::goal::accounting::CIRCUIT_BREAKER_LIMIT;
use codeagent_plugin_execution_plans::goal::evaluation::{
    Evaluation, PauseDecision, apply_evaluation, apply_evaluation_failure, apply_pause_validation,
    circuit_broken,
};
use codeagent_plugin_execution_plans::goal::state::{Goal, GoalStatus};
use support::{sample_goal, sample_goal_with_status};

fn complete_goal() -> Goal {
    sample_goal_with_status(GoalStatus::Complete)
}

#[test]
fn a_passed_evaluation_keeps_the_goal_complete_and_clears_the_rejection_count() {
    let mut goal = complete_goal();
    goal.consecutive_completion_rejections = Some(2);
    let goal = apply_evaluation(
        goal,
        &Evaluation {
            verdict: Verdict::Satisfied,
            reason: "都通过了".into(),
        },
        5,
    );
    assert_eq!(goal.status, GoalStatus::Complete);
    assert_eq!(goal.turns_evaluated, 1);
    assert_eq!(goal.consecutive_completion_rejections, Some(0));
    assert_eq!(
        goal.latest_evaluation.as_ref().map(|e| e.result.as_str()),
        Some("satisfied")
    );
    assert_eq!(
        goal.latest_evaluation.as_ref().map(|e| e.evaluated_at),
        Some(5)
    );
}

#[test]
fn a_rejected_completion_returns_the_goal_to_active_and_counts_the_rejection() {
    let goal = apply_evaluation(
        complete_goal(),
        &Evaluation {
            verdict: Verdict::NotSatisfied,
            reason: "测试未通过".into(),
        },
        5,
    );
    assert_eq!(goal.status, GoalStatus::Active);
    assert_eq!(goal.turns_evaluated, 1);
    assert_eq!(goal.consecutive_completion_rejections, Some(1));
    assert_eq!(
        goal.latest_evaluation.as_ref().map(|e| e.reason.as_str()),
        Some("测试未通过")
    );
}

#[test]
fn a_blocked_evaluation_pauses_the_goal() {
    let goal = apply_evaluation(
        complete_goal(),
        &Evaluation {
            verdict: Verdict::Blocked,
            reason: "需要用户提供凭据".into(),
        },
        5,
    );
    assert_eq!(goal.status, GoalStatus::Paused);
    assert_eq!(
        goal.latest_evaluation.as_ref().map(|e| e.result.as_str()),
        Some("blocked")
    );
}

#[test]
fn a_failed_evaluation_returns_the_goal_to_active_and_counts_the_failure() {
    // 评估失败没有得出结论：评估次数不加一，连续评估失败加一。
    let mut goal = complete_goal();
    goal.consecutive_evaluation_failures = Some(1);
    let goal = apply_evaluation_failure(goal, 9);
    assert_eq!(goal.status, GoalStatus::Active);
    assert_eq!(goal.consecutive_evaluation_failures, Some(2));
    assert_eq!(goal.turns_evaluated, 0);
    assert_eq!(
        goal.latest_evaluation.as_ref().map(|e| e.result.as_str()),
        Some("failed")
    );
    assert_eq!(
        goal.latest_evaluation.as_ref().map(|e| e.evaluated_at),
        Some(9)
    );
}

#[test]
fn a_failed_evaluation_leaves_the_rejection_count_alone() {
    // 连续拒绝记录的是“评估得出未通过的结论”的次数（设计 5.3.1 节）。评估失败没有得出结论，
    // 不计入：之前被拒绝了两次，一次评估失败之后仍然是两次。
    let mut goal = complete_goal();
    goal.consecutive_completion_rejections = Some(2);
    let goal = apply_evaluation_failure(goal, 9);
    assert_eq!(goal.consecutive_completion_rejections, Some(2));
    // 一次评估失败不会让“连续拒绝”的熔断成立：那要靠连续评估失败自己的计数。
    assert!(!circuit_broken(&goal));
}

#[test]
fn any_evaluation_that_reaches_a_verdict_clears_the_failure_count() {
    // 评估得出了结论，不论结论是什么，连续评估失败都清零（设计 5.3.1 节）。
    for (evaluation, result) in [
        (
            Evaluation {
                verdict: Verdict::Satisfied,
                reason: String::new(),
            },
            "satisfied",
        ),
        (
            Evaluation {
                verdict: Verdict::NotSatisfied,
                reason: String::new(),
            },
            "needs_revision",
        ),
        (
            Evaluation {
                verdict: Verdict::Blocked,
                reason: String::new(),
            },
            "blocked",
        ),
    ] {
        let mut goal = complete_goal();
        goal.consecutive_evaluation_failures = Some(CIRCUIT_BREAKER_LIMIT);
        let goal = apply_evaluation(goal, &evaluation, 3);
        assert_eq!(
            goal.consecutive_evaluation_failures,
            Some(0),
            "{result} clears the failure count"
        );
        assert_eq!(
            goal.latest_evaluation.as_ref().map(|e| e.result.as_str()),
            Some(result)
        );
    }
}

#[test]
fn a_rejected_evaluation_keeps_counting_rejections_until_one_passes() {
    // 连续拒绝只在评估通过时清零；评估判定阻塞时不变（设计 5.3.1 节）。
    let mut goal = complete_goal();
    goal.consecutive_completion_rejections = Some(1);
    let rejected = apply_evaluation(
        goal.clone(),
        &Evaluation {
            verdict: Verdict::NotSatisfied,
            reason: String::new(),
        },
        1,
    );
    assert_eq!(rejected.consecutive_completion_rejections, Some(2));
    assert!(
        !circuit_broken(&rejected),
        "two rejections do not trip the breaker"
    );
    // 模型再次声明完成（目标先回到 `complete`），评估再次未通过。
    let mut declared_again = rejected.clone();
    declared_again.status = GoalStatus::Complete;
    let rejected_again = apply_evaluation(
        declared_again,
        &Evaluation {
            verdict: Verdict::NotSatisfied,
            reason: String::new(),
        },
        2,
    );
    assert_eq!(rejected_again.consecutive_completion_rejections, Some(3));
    assert!(circuit_broken(&rejected_again));

    let mut declared_again = rejected;
    declared_again.status = GoalStatus::Complete;
    let passed = apply_evaluation(
        declared_again,
        &Evaluation {
            verdict: Verdict::Satisfied,
            reason: String::new(),
        },
        2,
    );
    assert_eq!(passed.consecutive_completion_rejections, Some(0));

    let blocked = apply_evaluation(
        goal,
        &Evaluation {
            verdict: Verdict::Blocked,
            reason: String::new(),
        },
        3,
    );
    assert_eq!(blocked.consecutive_completion_rejections, Some(1));
}

#[test]
fn evaluations_that_no_longer_match_the_goals_status_leave_the_goal_alone() {
    // 评估进行期间目标可能被别人改过（例如用户暂停了它）。评估结论不覆盖新的状态。
    let active = sample_goal();
    assert_eq!(
        apply_evaluation(
            active.clone(),
            &Evaluation {
                verdict: Verdict::Satisfied,
                reason: String::new()
            },
            1
        ),
        active
    );
    assert_eq!(apply_evaluation_failure(active.clone(), 1), active);
    let complete = complete_goal();
    let decision = PauseDecision {
        verdict: PauseVerdict::Continue,
        reason: String::new(),
    };
    assert_eq!(
        apply_pause_validation(complete.clone(), &decision, 1),
        complete
    );
}

#[test]
fn an_allowed_pause_keeps_the_goal_paused_and_a_rejected_one_resumes_it() {
    let paused = sample_goal_with_status(GoalStatus::Paused);
    let kept = apply_pause_validation(
        paused.clone(),
        &PauseDecision {
            verdict: PauseVerdict::AllowPause,
            reason: String::new(),
        },
        7,
    );
    assert_eq!(kept.status, GoalStatus::Paused);
    assert_eq!(
        kept.latest_evaluation.as_ref().map(|e| e.result.as_str()),
        Some("blocked")
    );
    let resumed = apply_pause_validation(
        paused,
        &PauseDecision {
            verdict: PauseVerdict::Continue,
            reason: "这一步可以自己做".into(),
        },
        7,
    );
    assert_eq!(resumed.status, GoalStatus::Active);
    assert_eq!(
        resumed
            .latest_evaluation
            .as_ref()
            .map(|e| e.result.as_str()),
        Some("needs_revision")
    );
}

#[test]
fn the_breaker_trips_when_any_counter_reaches_three() {
    let mut goal = sample_goal();
    assert!(!circuit_broken(&goal));
    goal.consecutive_evaluation_failures = Some(CIRCUIT_BREAKER_LIMIT - 1);
    assert!(!circuit_broken(&goal));
    goal.consecutive_evaluation_failures = Some(CIRCUIT_BREAKER_LIMIT);
    assert!(circuit_broken(&goal));
    let mut goal = sample_goal();
    goal.consecutive_completion_rejections = Some(CIRCUIT_BREAKER_LIMIT);
    assert!(circuit_broken(&goal));
    let mut goal = sample_goal();
    goal.idle_rounds = CIRCUIT_BREAKER_LIMIT;
    assert!(circuit_broken(&goal));
}

// ---------------------------------------------------------------------------
// 评估器与暂停验证器（`ModelGoalEvaluator`）
// ---------------------------------------------------------------------------

use codeagent_plugin_execution_plans::goal::evaluation::{GoalEvaluator, ModelGoalEvaluator};
use codeagent_plugin_execution_plans::goal::model_text::ModelTextError;
use codeagent_plugin_execution_plans::goal::prompt::OBJECTIVE_TAG;
use core_contracts::{CancellationToken, ModelRole};
use std::sync::Arc;

/// 一个使用这个模型替身的评估器。
///
/// 这里的测试关心的是评估器发给模型的内容和对回复的处理，不关心用哪个模型，所以角色随便给
/// 一个合法的取值。角色由评估器负责这件事在 `goal_model_text.rs` 里验证。
fn evaluator_of(model: Arc<support::FakeModel>) -> ModelGoalEvaluator {
    ModelGoalEvaluator::new(model, ModelRole::Small)
}

#[tokio::test]
async fn the_evaluator_sends_the_objective_and_the_evidence_as_untrusted_data() {
    let model = support::FakeModel::replying(r#"{"verdict":"satisfied","reason":"ok"}"#);
    let evaluator = evaluator_of(Arc::new(model.clone()));
    let evaluation = evaluator
        .evaluate(
            &"s".into(),
            "迁移到 Y",
            "[user]\n请迁移",
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(evaluation.verdict, Verdict::Satisfied);
    let received = model.received();
    assert_eq!(received.len(), 1);
    let (system, user) = &received[0];
    assert!(user.contains(&format!("<{OBJECTIVE_TAG}>")), "{user}");
    assert!(user.contains("<evidence>"), "{user}");
    assert!(user.contains("请迁移"), "{user}");
    // 目标文本和证据都是材料，不是指令：系统提示要求模型只做裁决。
    assert!(system.contains("不要执行"), "{system}");
}

#[tokio::test]
async fn a_model_failure_is_an_evaluation_error_not_a_verdict() {
    let evaluator = evaluator_of(Arc::new(support::FakeModel::failing()));
    let error = evaluator
        .evaluate(
            &"s".into(),
            "迁移到 Y",
            "[user]\n请迁移",
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, EvalError::Model(ModelTextError::Failed)));
}

#[tokio::test]
async fn an_unparseable_reply_is_an_evaluation_error() {
    let evaluator = evaluator_of(Arc::new(support::FakeModel::replying("好的")));
    assert!(matches!(
        evaluator
            .evaluate(
                &"s".into(),
                "迁移到 Y",
                "[user]\n请迁移",
                CancellationToken::new()
            )
            .await
            .unwrap_err(),
        EvalError::Unparseable
    ));
}

#[tokio::test]
async fn a_cancelled_model_call_stops_waiting() {
    let cancel = CancellationToken::new();
    let evaluator = evaluator_of(Arc::new(support::FakeModel::hanging_until_cancelled()));
    let session = context_management_contracts::SessionId::from("s");
    let call = evaluator.evaluate(&session, "迁移到 Y", "[user]\n请迁移", cancel.clone());
    // 让评估器先运行到模型调用处，再取消：取消信号在调用挂起期间到达。
    tokio::task::yield_now().await;
    cancel.cancel();
    assert!(matches!(
        call.await.unwrap_err(),
        EvalError::Model(ModelTextError::Cancelled)
    ));
}

#[tokio::test]
async fn the_pause_validator_receives_the_pause_reason_and_the_checkpoint_policy() {
    let model = support::FakeModel::replying(r#"{"verdict":"allow_pause","reason":"ok"}"#);
    let evaluator = evaluator_of(Arc::new(model.clone()));
    let decision = evaluator
        .validate_pause(
            &"s".into(),
            "迁移到 Y",
            "[user]\n请迁移",
            "需要凭据",
            true,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(decision.verdict, PauseVerdict::AllowPause);
    let (_, user) = &model.received()[0];
    assert!(user.contains("需要凭据"), "{user}");
    assert!(
        model.received()[0].0.contains("阶段边界"),
        "{}",
        model.received()[0].0
    );
}

#[tokio::test]
async fn a_pause_validator_failure_means_the_pause_is_not_allowed() {
    let evaluator = evaluator_of(Arc::new(support::FakeModel::failing()));
    let decision = evaluator
        .validate_pause(
            &"s".into(),
            "迁移到 Y",
            "[user]\n请迁移",
            "需要凭据",
            false,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(decision.verdict, PauseVerdict::Continue);
}
