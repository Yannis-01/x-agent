//! `normalize_tag` 的校验边界：规范化规则、空值语义、控制字符、长度上限与保留字。

use codeagent_plugin_session_management::codeagent::session_meta_tag::normalize_tag;
use context_management_contracts::session::session_meta_tag::TagViolation;

#[test]
fn accepted_values_are_normalized() {
    assert_eq!(normalize_tag("foo"), Ok(Some("foo".to_owned())));
    assert_eq!(normalize_tag("##foo"), Ok(Some("foo".to_owned())));
    assert_eq!(normalize_tag("  foo  "), Ok(Some("foo".to_owned())));
    let longest = "中".repeat(64_usize);
    assert_eq!(normalize_tag(&longest), Ok(Some(longest)));
}

#[test]
fn empty_values_mean_removal() {
    for raw in ["", "   ", "#"] {
        assert_eq!(normalize_tag(raw), Ok(None), "{raw:?}");
    }
}

#[test]
fn control_characters_are_rejected() {
    assert_eq!(
        normalize_tag("a\u{0007}b"),
        Err(TagViolation::ControlCharacter)
    );
    assert_eq!(
        normalize_tag("a\u{009F}b"),
        Err(TagViolation::ControlCharacter)
    );
}

#[test]
fn oversized_values_are_rejected() {
    assert_eq!(
        normalize_tag(&"a".repeat(65_usize)),
        Err(TagViolation::TooLong)
    );
}

#[test]
fn reserved_values_are_rejected_case_insensitively() {
    assert_eq!(
        normalize_tag("archived"),
        Err(TagViolation::Reserved("archived"))
    );
    assert_eq!(
        normalize_tag("#ARCHIVED"),
        Err(TagViolation::Reserved("archived"))
    );
    assert_eq!(normalize_tag("all"), Err(TagViolation::Reserved("all")));
    assert_eq!(normalize_tag("ALL"), Err(TagViolation::Reserved("all")));
}
