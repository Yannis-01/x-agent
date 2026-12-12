//! 工具决策合并的优先级。

use super::*;

#[test]
fn ut_strict_decision_prefers_deny_then_ask() {
    let allow = strict_decision(PreToolDecision::Allow, DecisionKind::Allow, None);
    assert_eq!(allow, PreToolDecision::Allow);
    let ask = strict_decision(allow, DecisionKind::Ask, Some("review".to_owned()));
    assert_eq!(
        ask,
        PreToolDecision::Ask {
            reason: "review".to_owned()
        }
    );
    let deny = strict_decision(ask, DecisionKind::Deny, Some("blocked".to_owned()));
    assert_eq!(
        deny,
        PreToolDecision::Deny {
            reason: "blocked".to_owned()
        }
    );
}

#[test]
fn ut_compacting_instructions_follow_legacy_join_semantics() {
    assert_eq!(
        compacting_instruction_text(Some("focus"), &["a", "b"]).as_deref(),
        Some("focus\n\na\nb")
    );
    assert_eq!(
        compacting_instruction_text(None, &["a", "b"]).as_deref(),
        Some("a\nb")
    );
    assert_eq!(
        compacting_instruction_text(Some("focus"), &[]).as_deref(),
        Some("focus")
    );
    assert_eq!(compacting_instruction_text(None, &[]), None);
}

#[test]
fn ut_shell_env_view_round_trips_strings_and_removals() {
    let mut env = BTreeMap::new();
    env.insert(OsString::from("PATH"), Some(OsString::from("C:/bin")));
    env.insert(OsString::from("EMPTY"), None);

    let view = shell_env_view(&env);
    let restored = view.as_object().map(shell_env_from_view).unwrap();

    assert_eq!(restored, env);
}
