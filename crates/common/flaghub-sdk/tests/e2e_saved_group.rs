mod support;

use axum::{Json, Router, routing::get};
use codeagent_flaghub_sdk::{EvalSource, FeatureFlagSDK, RefreshOutcome, SdkInitOptions};
use serde_json::json;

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
