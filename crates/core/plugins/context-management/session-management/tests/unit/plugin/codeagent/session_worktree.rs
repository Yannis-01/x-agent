use super::*;

#[test]
fn deferred_survives_composition_and_outranks_ask() {
    let deferred = PreToolDecision::Deferred {
        reason: "wait".into(),
    };
    assert!(matches!(
        stricter_decision(PreToolDecision::Allow, deferred.clone()),
        PreToolDecision::Deferred { .. }
    ));
    assert!(matches!(
        stricter_decision(
            deferred,
            PreToolDecision::Ask {
                reason: String::new()
            }
        ),
        PreToolDecision::Deferred { .. }
    ));
}
