use codeagent_flaghub_sdk::{EvalContext, EvalSource, FeatureDefinition, evaluate_feature};
use serde_json::json;
use std::collections::HashMap;

#[test]
fn typed_evaluation_uses_experiment_entity_and_explicit_user_id() {
    let feature: FeatureDefinition = serde_json::from_value(json!({
        "keyName":"preview","defaultValue":"default","valueType":"string",
        "rules":[
            {"kind":"experiment","enabled":true,"experimentId":8_u64},
            {"kind":"experiment","enabled":true,"experimentId":9_u64,
             "conditions":[{"attribute":"userId","operator":"=","value":"stale"}]}
        ]
    }))
    .unwrap();
    let experiments = HashMap::from([
        (8, serde_json::from_value(json!({
            "id":8_u64,"key":"zero","status":"running","variations":[{"key":"last","value":"skip","weight":0_u64}]
        })).unwrap()),
        (9, serde_json::from_value(json!({
            "id":9_u64,"key":"targeted","status":"running","valueType":"number",
            "conditions":[{"attribute":"userId","operator":"=","value":"alice"}],
            "variations":[{"key":"blue","value":"7","weight":1_u64}]
        })).unwrap()),
    ]);
    let context = EvalContext {
        user_id: "alice".into(),
        attributes: HashMap::from([("userId".into(), json!("wrong-id"))]),
    };
    let result = evaluate_feature(&feature, &context, Some(&experiments), None);
    assert_eq!(result.source, EvalSource::Experiment);
    assert_eq!(result.experiment_id, Some(9));
    assert_eq!(result.variation_key.as_deref(), Some("blue"));
    assert_eq!(result.decoded_value(), Some(json!(7_u64)));
    assert_eq!(
        evaluate_feature(&feature, &EvalContext::default(), Some(&experiments), None).source,
        EvalSource::DefaultValue
    );
}
