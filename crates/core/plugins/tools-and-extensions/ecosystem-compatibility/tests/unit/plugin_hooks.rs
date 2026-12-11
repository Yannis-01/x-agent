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
