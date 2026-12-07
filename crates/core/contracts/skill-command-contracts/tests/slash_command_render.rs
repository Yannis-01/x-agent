use skill_command_contracts::{Rendering, command_input, render, split_arguments};

fn rendering<'a>(
    declared: &'a [String],
    arguments: &'a [String],
    raw: &'a str,
    variables: &'a [(&'a str, &'a str)],
) -> Rendering<'a> {
    Rendering {
        declared,
        arguments,
        raw_arguments: raw,
        variables,
    }
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

#[test]
fn arguments_split_on_whitespace_and_keep_quoted_words_together() {
    assert_eq!(split_arguments(""), Vec::<String>::new());
    assert_eq!(split_arguments("  42  "), strings(&["42"]));
    assert_eq!(
        split_arguments("fix the bug"),
        strings(&["fix", "the", "bug"])
    );
    assert_eq!(
        split_arguments(r#"fix "the bug" now"#),
        strings(&["fix", "the bug", "now"])
    );
    assert_eq!(split_arguments("'a b' \"c d\""), strings(&["a b", "c d"]));
}

#[test]
fn all_arguments_replace_either_spelling() {
    let args = strings(&["a", "b"]);
    for body in ["run $ARGUMENTS now", "run $* now"] {
        assert_eq!(
            render(body, &rendering(&[], &args, "a b", &[])),
            "run a b now",
            "{body}"
        );
    }
}

#[test]
fn without_a_placeholder_the_arguments_are_appended_once() {
    let args = strings(&["a", "b"]);
    assert_eq!(
        render("Body.\n", &rendering(&[], &args, "a b", &[])),
        "Body.\n\n命令参数：\na b\n",
    );
    assert_eq!(render("Body.", &rendering(&[], &[], "", &[])), "Body.");
}

#[test]
fn indexed_arguments_are_zero_based() {
    let args = strings(&["first", "second"]);
    let rendered = render(
        "$0 $1 $2 $ARGUMENTS[0] $ARGUMENTS[1] $ARGUMENTS[2]",
        &rendering(&[], &args, "first second", &[]),
    );
    assert_eq!(rendered, "first second  first second ");
}

#[test]
fn an_indexed_placeholder_consumes_the_arguments_without_appending() {
    let args = strings(&["first"]);
    let rendered = render("Use $ARGUMENTS[0].", &rendering(&[], &args, "first", &[]));
    assert_eq!(rendered, "Use first.");
}

#[test]
fn named_arguments_follow_the_declared_order() {
    let declared = strings(&["issue_number", "priority"]);
    let args = strings(&["42", "high"]);
    let rendered = render(
        "Fix $issue_number with $priority. $unknown stays.",
        &rendering(&declared, &args, "42 high", &[]),
    );
    assert_eq!(rendered, "Fix 42 with high. $unknown stays.");
}

#[test]
fn a_name_is_matched_as_a_whole_identifier() {
    let declared = strings(&["issue"]);
    let args = strings(&["42"]);
    let rendered = render(
        "$issue $issue_number $issue/sub",
        &rendering(&declared, &args, "42", &[]),
    );
    // `$issue_number` 是另一个名称，不会被替换；`$issue/sub` 中的 `$issue`
    // 之后不再是标识符字符，所以它是完整的名称，会被替换。
    assert_eq!(rendered, "42 $issue_number 42/sub");
}

#[test]
fn malformed_placeholders_are_kept_as_written() {
    let rendered = render(
        "$ARGUMENTS[abc] $ARGUMENTS[ $ARGUMENTS]",
        &rendering(&[], &strings(&["x"]), "x", &[]),
    );
    // 第三个 `$ARGUMENTS` 后面是 `]`，它是代表全部参数的占位符，`]` 原样保留。
    assert_eq!(rendered, "$ARGUMENTS[abc] $ARGUMENTS[ x]");
}

#[test]
fn built_in_variables_are_replaced_only_when_a_value_is_given() {
    let variables = [("CODEAGENT3_SKILL_DIR", "/work/skills/demo")];
    let rendered = render(
        "See ${CODEAGENT3_SKILL_DIR}/ref.md and ${CODEAGENT3_SESSION_ID}.",
        &rendering(&[], &[], "", &variables),
    );
    assert_eq!(
        rendered,
        "See /work/skills/demo/ref.md and ${CODEAGENT3_SESSION_ID}."
    );
}

#[test]
fn a_dollar_sign_that_starts_no_placeholder_is_kept() {
    assert_eq!(
        render("cost $ and $HOME", &rendering(&[], &[], "", &[])),
        "cost $ and $HOME"
    );
    assert_eq!(render("pay $", &rendering(&[], &[], "", &[])), "pay $");
    // `$5` 是第 5 个位置参数的写法；没有这个参数时替换为空。
    assert_eq!(render("cost $5", &rendering(&[], &[], "", &[])), "cost ");
}

#[test]
fn command_input_keeps_its_original_behaviour() {
    assert_eq!(command_input("Review $ARGUMENTS.", " 42 "), "Review 42.");
    assert_eq!(
        command_input("Review.", " 42 "),
        "Review.\n\n命令参数：\n42\n"
    );
    assert_eq!(command_input("Review.", "   "), "Review.");
    assert_eq!(command_input("Review $ARGUMENTS.", ""), "Review .");
}
