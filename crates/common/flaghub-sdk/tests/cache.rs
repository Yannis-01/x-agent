use codeagent_flaghub_sdk::{FeatureCache, FeatureFlagCacheData};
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
