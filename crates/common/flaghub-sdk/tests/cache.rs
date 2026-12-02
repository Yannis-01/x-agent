use codeagent_flaghub_sdk::{Client, FeatureCache, FeatureFlagCacheData, attribute_store::Values};
use serde_json::json;
use std::fs;

#[tokio::test]
async fn cache_reads_the_shared_format_and_indexes_groups_and_experiments() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("feature-flag-cache.json");
    let cached = json!({
        "version": 42_u64,
        "lastRefreshAt": "2026-11-25T10:00:00.000Z",
        "features": {"preview": {"defaultValue":"false","valueType":"boolean","rules":[]}},
        "savedGroups": {"team":{"id":9_u64,"type":"list","attributeKey":"department","values":["R&D/"],"valueMatchType":"belongs"}},
        "experiments": {"03":{"id":3_u64,"key":"exp","status":"running","variations":[]}}
    });
    fs::write(&path, serde_json::to_vec(&cached).unwrap()).unwrap();

    let cache = FeatureCache::with_path(Some(path.clone()));
    assert_eq!(cache.get_version(), 42);
    assert_eq!(cache.get_last_refresh_at(), "2026-11-25T10:00:00.000Z");
    assert_eq!(cache.get_feature_count(), 1);
    assert_eq!(
        cache.get_feature("preview").unwrap().key_name.as_deref(),
        Some("preview")
    );
    assert_eq!(
        cache.get_saved_group("team"),
        cache.get_saved_group_by_id(9)
    );
    assert!(cache.get_saved_groups_by_id().contains_key(&9));
    assert_eq!(cache.get_experiment(3).unwrap().key, "exp");
    assert!(cache.get_experiments().contains_key(&3));

    let mut next: FeatureFlagCacheData = serde_json::from_value(cached).unwrap();
    next.version = 43;
    next.features.clear();
    cache.set_config(next);
    assert_eq!(cache.get_feature_count(), 0);
    cache.save_disk().await.unwrap();
    let reopened = FeatureCache::with_path(Some(path.clone()));
    assert_eq!(reopened.get_version(), 43);
    assert!(reopened.get_feature("preview").is_none());
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    fs::write(&path, b"{broken").unwrap();
    reopened.load_disk().await.unwrap();
    assert_eq!(reopened.get_version(), 43);
    assert_eq!(FeatureCache::with_path(Some(path)).get_version(), 0);
    reopened.clear();
    assert!(reopened.get_saved_group_by_id(9).is_none());
    assert!(reopened.get_experiments().is_empty());
}

#[test]
fn hosted_cache_reload_detects_semantic_changes_even_at_the_same_version() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("feature-flag-cache.json");
    let mut snapshot = json!({
        "version": 42_i64,
        "lastRefreshAt": "2026-11-25T10:00:00.000Z",
        "features": {
            "preview": {"defaultValue":"false","valueType":"boolean"},
            "restricted": {"defaultValue":"false","valueType":"boolean","rules":[{
                "kind":"force","enabled":true,"value":"true",
                "savedGroups":[{"matchType":"all","savedGroups":[1_i64]}]
            }]}
        },
        "savedGroups": {}
    });
    let write = |snapshot: &serde_json::Value| fs::write(&path, snapshot.to_string()).unwrap();
    write(&snapshot);
    let client = Client::offline(Some(path.clone()));
    let evaluate = |key: &str| {
        client
            .evaluate(key, &Values::new())
            .and_then(|result| result.decoded_value())
    };

    snapshot["lastRefreshAt"] = json!("2026-11-25T10:05:00.000Z");
    write(&snapshot);
    assert!(!client.reload_cache());

    snapshot["features"]["preview"]["defaultValue"] = json!("true");
    write(&snapshot);
    assert!(client.reload_cache());
    assert_eq!(evaluate("preview"), Some(json!(true)));

    assert_eq!(evaluate("restricted"), Some(json!(true)));
    snapshot["savedGroups"]["team"] = json!({
        "type":"list","id":1_i64,"attributeKey":"department","values":["Engineering/"]
    });
    write(&snapshot);
    assert!(client.reload_cache());
    assert_eq!(evaluate("restricted"), Some(json!(false)));

    snapshot["version"] = json!(43_i64);
    write(&snapshot);
    assert!(client.reload_cache());
}
