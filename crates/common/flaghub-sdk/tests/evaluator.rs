use codeagent_flaghub_sdk::{Client, EvaluationSource, attribute_store::Values, hash_bucket};
use serde_json::{Value, json};
use std::{fs, path::Path};

fn legacy_config(path: &Path, features: Value, saved_groups: Value, experiments: Value) -> Client {
    let cache = path.join("feature-flag-cache.json");
    fs::write(
        &cache,
        json!({
            "version": 9_u64,
            "lastRefreshAt": "2026-11-25T10:00:00.000Z",
            "features": features,
            "savedGroups": saved_groups,
            "experiments": experiments,
        })
        .to_string(),
    )
    .unwrap();
    Client::offline(Some(cache))
}

fn bool_feature(rules: Value) -> Value {
    json!({"valueType": "boolean", "defaultValue": "false", "rules": rules})
}

fn condition(operator: &str, value: Value) -> Value {
    json!({"attribute": "test", "operator": operator, "value": value})
}

#[test]
fn conditions_cover_the_operator_table_and_combination_boundaries() {
    let cases = [
        ("=", json!("foo"), json!("foo"), true),
        ("=", json!("foo"), json!(["bar", "foo"]), true),
        ("!=", json!("foo"), json!(["bar", "foo"]), false),
        ("!=", json!("foo"), json!(["bar"]), true),
        (">", json!(2_u64), json!("2.1"), true),
        (">", json!(2_u64), json!([3_u64]), false),
        (">=", json!(2_u64), json!("2"), true),
        ("<", json!(2_u64), json!(1_u64), true),
        ("<=", json!(2_u64), json!(2_u64), true),
        ("<=", json!(2_u64), json!("not-number"), false),
        ("contains", json!("oo"), json!(["bar", "foo"]), true),
        ("not contains", json!("oo"), json!(["bar", "foo"]), false),
        ("in", json!("a,b"), json!(["b", "c"]), true),
        ("not in", json!("a,b"), json!("c"), true),
        ("regex", json!("^foo"), json!(["bar", "foobar"]), true),
        ("not regex", json!("^foo$"), json!(["bar", "foobar"]), true),
        ("regex", json!("["), json!("a"), false),
        ("not regex", json!("["), json!("a"), false),
        ("belongs", json!("A/,B/"), json!(["C/", "B/child/"]), true),
        ("not belongs", json!("A/,B/,"), json!("C/"), true),
        ("!=", json!("foo"), Value::Null, false),
        ("not in", json!("a,b"), json!(""), false),
        ("no such operator", json!(0_u64), json!(1_u64), false),
    ];
    let mut features = serde_json::Map::new();
    for (index, (operator, value, _, _)) in cases.iter().enumerate() {
        features.insert(
            index.to_string(),
            bool_feature(json!([{
                "kind": "force", "enabled": true, "value": "true",
                "conditions": [condition(operator, value.clone())]
            }])),
        );
    }
    for mode in ["all", "any", "none"] {
        features.insert(
            mode.into(),
            bool_feature(json!([{
                "kind": "force", "enabled": true, "value": "true",
                "conditionsMatchType": mode, "conditions": []
            }])),
        );
        features.insert(
            format!("{mode}_mixed"),
            bool_feature(json!([{
                "kind": "force", "enabled": true, "value": "true",
                "conditionsMatchType": mode,
                "conditions": [condition("=", json!("yes")), condition("=", json!("no"))]
            }])),
        );
    }
    let temp = tempfile::tempdir().unwrap();
    let client = legacy_config(temp.path(), features.into(), json!({}), json!({}));
    let evaluate = |key: &str, value| {
        client
            .evaluate(key, &Values::from([("test".into(), value)]))
            .unwrap()
            .decoded_value()
            .unwrap()
            .as_bool()
            .unwrap()
    };
    for (index, (operator, _, value, expected)) in cases.into_iter().enumerate() {
        assert_eq!(
            evaluate(&index.to_string(), value),
            expected,
            "{index}: {operator}"
        );
    }
    for (key, expected) in [
        ("all", true),
        ("any", true),
        ("none", false),
        ("all_mixed", false),
        ("any_mixed", true),
        ("none_mixed", false),
    ] {
        assert_eq!(evaluate(key, json!("yes")), expected, "{key}");
    }
    assert!(client.evaluate("missing", &Values::new()).is_none());
}

#[test]
fn ordered_rules_saved_groups_and_single_source_experiments_evaluate_from_the_cache() {
    let temp = tempfile::tempdir().unwrap();
    let client = legacy_config(
        temp.path(),
        json!({
            "rollout": bool_feature(json!([
                {"kind":"force","value":"true"},
                {"kind":"unknown","enabled":true,"value":"true"},
                {"kind":"rollout","enabled":true,"value":"true","coverage":0.071_f64,"hashVersion":1_u64}
            ])),
            "experiment": {
                "valueType": "string", "defaultValue":"default",
                "rules":[
                    {"kind":"experiment","enabled":true},
                    {"kind":"experiment","enabled":true,"experimentId":8_u64},
                    {"kind":"experiment","enabled":true,"experimentId":999_u64},
                    {"kind":"experiment","enabled":true,"experimentId":9_u64,"value":"old-value","variations":[{"key":"stale"}],"conditions":[{"attribute":"userId","operator":"=","value":"nobody"}]}
                ]
            },
            "groups": bool_feature(json!([{
                "kind":"force","enabled":true,"value":"true",
                "savedGroups":[{"matchType":"all","savedGroups":[1_u64,2_u64,1000_u64]}, {"matchType":"none","savedGroups":[3_u64]}]
            }])),
            "empty_any_group": bool_feature(json!([{
                "kind":"force","enabled":true,"value":"true","savedGroups":[{"matchType":"any","savedGroups":[]}]
            }]))
        }),
        json!({
            "departments":{"type":"list","id":1_u64,"attributeKey":"department","values":["R&D/"],"valueMatchType":"belongs"},
            "people":{"type":"conditions","id":2_u64,"conditions":[{"attribute":"userId","operator":"in","value":"alice,bob"}]},
            "excluded":{"type":"list","id":3_u64,"attributeKey":"platform_arch","values":["win32-x64"]}
        }),
        json!({
            "8":{"id":8_u64,"key":"paused","status":"stopped","variations":[{"key":"off","value":"paused","weight":1_u64}]},
            "9":{"id":9_u64,"key":"rollout","status":"running","valueType":"json","coverage":1_u64,
                "conditions":[{"attribute":"department","operator":"belongs","value":"R&D/"}],
                "variations":[
                    {"key":"zero","value":"null","weight":0_u64},
                    {"key":"a","value":"{\"limit\":8}","weight":1_u64},
                    {"key":"b","value":"{\"limit\":12}","weight":1_u64}
                ]}
        }),
    );
    let mut attrs = Values::from([
        ("userId".into(), json!("alice")),
        ("department".into(), json!(["Other/", "R&D/Child/"])),
        ("platform_arch".into(), json!("linux-x64")),
    ]);
    assert_eq!(
        client.evaluate("rollout", &attrs).unwrap().source,
        EvaluationSource::Rollout
    );
    let allocation = client.evaluate("experiment", &attrs).unwrap();
    assert_eq!(allocation.source, EvaluationSource::Experiment);
    assert_eq!(allocation.variation_key.as_deref(), Some("a"));
    assert_eq!(allocation.experiment_id, Some(9));
    assert_eq!(allocation.decoded_value(), Some(json!({"limit": 8_u64})));
    assert_eq!(
        client.evaluate("groups", &attrs).unwrap().source,
        EvaluationSource::Force
    );
    assert_eq!(
        client.evaluate("empty_any_group", &attrs).unwrap().source,
        EvaluationSource::DefaultValue
    );
    attrs.remove("userId");
    for key in ["rollout", "experiment", "groups"] {
        assert_eq!(
            client.evaluate(key, &attrs).unwrap().source,
            EvaluationSource::DefaultValue
        );
    }
}

#[test]
fn hash_bucket_matches_reference_vectors_for_both_versions() {
    for (seed, attr, v1, v2) in [
        (
            "rollout",
            "alice",
            0.07001901231706142_f64,
            0.3743379335908551_f64,
        ),
        (
            "rollout",
            "李雷",
            0.732629673788324_f64,
            0.48102969258808653_f64,
        ),
        ("", "", 0.22782602719962597_f64, 0.6939718215238968_f64),
    ] {
        assert_eq!(hash_bucket(seed, attr, Some(1)), v1);
        assert_eq!(hash_bucket(seed, attr, None), v2);
        assert_eq!(hash_bucket(seed, attr, Some(99)), v2);
    }
}
