//! prompt 型 hook 的模型定向与出参映射。
use super::super::super::plugin::prompt::target;

#[test]
fn model_option_becomes_the_inference_target() {
    let target = target(Some("gpt-x".into())).expect("a target is selected");
    assert_eq!(target.route, None);
    assert_eq!(target.model_id.as_deref(), Some("gpt-x"));
}

#[test]
fn without_model_the_scope_default_is_used() {
    assert!(target(None).is_none());
}
