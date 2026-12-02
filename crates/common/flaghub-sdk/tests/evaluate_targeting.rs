use codeagent_flaghub_sdk::{
    Attributes, MatchType, SavedGroupEntry, SavedGroupTargeting, SimpleCondition, TargetingRuleRef,
    match_condition, match_conditions, match_saved_group, match_saved_group_targeting,
    targeting_matches,
};
use serde_json::json;
use std::collections::HashMap;

#[test]
fn public_targeting_covers_missing_and_empty_groups_and_condition_modes() {
    let attrs = Attributes::from([("department".into(), json!(["Other/", "R&D/West/"]))]);
    let condition = SimpleCondition {
        attribute: "department".into(),
        operator: "belongs".into(),
        value: json!("R&D/,"),
    };
    let group: SavedGroupEntry = serde_json::from_value(json!({
        "id":1_u64,"type":"conditions","conditionsMatchType":"none","conditions":[]
    }))
    .unwrap();
    let groups = HashMap::from([(1, group.clone())]);
    assert!(match_condition(&condition, &attrs));
    assert!(match_conditions(&[], &attrs, MatchType::Any));
    assert!(!match_conditions(&[], &attrs, MatchType::None));
    assert!(match_saved_group(&group, &attrs));
    for (mode, empty, missing) in [
        (MatchType::All, true, true),
        (MatchType::Any, false, true),
        (MatchType::None, true, false),
    ] {
        let mut target = SavedGroupTargeting {
            match_type: mode,
            ..Default::default()
        };
        assert_eq!(
            match_saved_group_targeting(&target, &attrs, Some(&groups)),
            empty
        );
        target.saved_groups.push(555);
        assert_eq!(
            match_saved_group_targeting(&target, &attrs, Some(&groups)),
            missing
        );
    }
    let conditions = [condition];
    let targets = [SavedGroupTargeting {
        saved_groups: vec![1],
        ..Default::default()
    }];
    assert!(targeting_matches(
        &TargetingRuleRef {
            conditions: Some(&conditions),
            saved_groups: Some(&targets),
            ..Default::default()
        },
        &attrs,
        Some(&groups),
    ));
}
