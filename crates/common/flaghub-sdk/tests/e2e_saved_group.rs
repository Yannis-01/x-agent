mod support;

use axum::{Json, Router, routing::get};
use codeagent_flaghub_sdk::{
    ConfigPayload, EvalContext, EvalSource, FeatureDefinition, FeatureFlagSDK, RefreshOutcome,
    SdkInitOptions, evaluate_feature, match_saved_group_targeting,
};
use serde_json::json;
use std::{collections::HashMap, fs};

#[tokio::test]
async fn group_rules_survive_http_refresh_and_offline_restart() {
    let flags = json!({
        "version":11_u64,
        "features":{"preview":{"defaultValue":"false","valueType":"boolean","rules":[{
            "kind":"force", "enabled":true, "value":"true",
            "savedGroups":[{"matchType":"all","savedGroups":[1_u64,2_u64,3_u64]}]
        }]}},
        "savedGroups":{
            "tree":{"type":"list","id":1_u64,"attributeKey":"department","values":["Engineering/"],"valueMatchType":"belongs"},
            "named":{"type":"list","id":2_u64,"attributeKey":"userId","values":["alice","bob"]},
            "platform":{"type":"conditions","id":3_u64,"conditions":[{"attribute":"platform_arch","operator":"contains","value":"linux"}]}
        }
    });
    let (base_url, server) = support::serve(
        Router::new()
            .route(
                "/ff/config/version",
                get(|| async { Json(json!({"data":11_u64})) }),
            )
            .route(
                "/ff/config",
                get(move || {
                    let flags = flags.clone();
                    async move { Json(json!({"data":flags})) }
                }),
            ),
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let cache = root.path().join("feature-flag-cache.json");
    let set_attributes = |sdk: &FeatureFlagSDK, user: &str| {
        sdk.attributes().set("userId", json!(user));
        sdk.attributes()
            .set("department", json!(["Other/", "Engineering/Child/"]));
        sdk.attributes().set("platform_arch", json!("linux-arm64"));
    };
    let sdk = FeatureFlagSDK::with_cache_path(Some(cache.clone()));
    sdk.init(SdkInitOptions {
        base_url,
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(sdk.check_and_refresh().await, RefreshOutcome::Updated);
    set_attributes(&sdk, "alice");
    assert_eq!(sdk.eval_feature("preview").source, EvalSource::Force);
    set_attributes(&sdk, "mallory");
    assert!(!sdk.is_on("preview"));
    sdk.destroy();
    server.abort();

    let offline = FeatureFlagSDK::with_cache_path(Some(cache));
    set_attributes(&offline, "bob");
    assert!(offline.is_on("preview"));
    assert_eq!(offline.get_version(), 11);
    offline
        .attributes()
        .set("department", json!("EngineeringX/"));
    assert!(!offline.is_on("preview"));
}

#[test]
fn unsupported_saved_groups_do_not_match_but_missing_groups_still_do() {
    let flag = |group_id: i64| {
        json!({"defaultValue":"false","valueType":"boolean","rules":[{
            "kind":"force", "enabled":true, "value":"true",
            "savedGroups":[{"matchType":"all","savedGroups":[group_id]}]
        }]})
    };
    let config = json!({
        "version": 11_i64,
        "features": {"restricted": flag(1), "missing": flag(2)},
        "savedGroups": {"unsupported": {"type":"unsupported","id":1_i64}}
    });
    let parsed: ConfigPayload = serde_json::from_value(config.clone()).unwrap();
    let groups = HashMap::from([(1_i64, parsed.saved_groups["unsupported"].clone())]);
    let context = EvalContext::default();
    let root = tempfile::tempdir().unwrap();
    let cache = root.path().join("feature-flag-cache.json");
    fs::write(&cache, config.to_string()).unwrap();
    let sdk = FeatureFlagSDK::with_cache_path(Some(cache));

    for (key, matches, source) in [
        ("restricted", false, EvalSource::DefaultValue),
        ("missing", true, EvalSource::Force),
    ] {
        let definition = FeatureDefinition::from(&parsed.features[key]);
        let group_target = &definition.rules[0].saved_groups.as_ref().unwrap()[0];
        assert_eq!(
            match_saved_group_targeting(group_target, &context.attributes, Some(&groups)),
            matches
        );
        assert_eq!(
            evaluate_feature(&definition, &context, None, Some(&groups)).source,
            source
        );
        assert_eq!(sdk.eval_feature(key).source, source);
    }
}
