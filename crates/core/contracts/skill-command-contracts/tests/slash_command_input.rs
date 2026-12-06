//! `/名称 参数` 调用提交给模型的内容：正文与参数怎样组合。

use skill_command_contracts::{ARGUMENTS_PLACEHOLDER, command_input};

#[test]
fn arguments_fill_every_placeholder() {
    let body = "检查编号 $ARGUMENTS 的改动，然后再次确认 $ARGUMENTS。";
    assert_eq!(
        command_input(body, "  42 "),
        "检查编号 42 的改动，然后再次确认 42。"
    );
}

#[test]
fn a_placeholder_without_arguments_becomes_empty() {
    assert_eq!(command_input("总结：$ARGUMENTS", ""), "总结：");
    assert_eq!(command_input("总结：$ARGUMENTS", "   \n"), "总结：");
}

#[test]
fn arguments_without_a_placeholder_are_appended_and_labelled() {
    let body = "把用户给出的参数原样回复。\n";
    assert_eq!(
        command_input(body, " 你好像很困 "),
        "把用户给出的参数原样回复。\n\n命令参数：\n你好像很困\n",
        "the model must see what the user typed after the name"
    );
}

#[test]
fn a_body_without_arguments_is_submitted_as_written() {
    let body = "只回复：pong\n";
    assert_eq!(command_input(body, ""), body);
    assert_eq!(command_input(body, " \t"), body);
}

#[test]
fn the_placeholder_is_the_documented_spelling() {
    assert_eq!(ARGUMENTS_PLACEHOLDER, "$ARGUMENTS");
}
