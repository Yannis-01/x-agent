mod support;

use axum::{Json, Router, routing::get};
use codeagent_flaghub_sdk::{
    ATTRIBUTE_REGISTRY, EvalSource, FeatureFlagSDK, SdkInitOptions, attribute_store::Store,
    clear_all_for_tests, collect_all_attributes, delete_attribute, get_attribute,
    get_attribute_key, get_feature_flag_sdk, register_attribute_collector, set_attribute,
    unregister_attribute_collector,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{sync::Notify, time::timeout};

#[tokio::test]
async fn sdk_warms_disk_decodes_values_and_unsubscribes_before_catch_up() {
    let requests = Arc::new(AtomicUsize::new(0));
    let attempts = requests.clone();
    let (base_url, server) = support::serve(Router::new().route(
        "/ff/config/version",
        get(move || {
            let attempts = attempts.clone();
            async move {
                attempts.fetch_add(1, Ordering::SeqCst);
                Json(json!({"data": 7_u64}))
            }
        }),
    ))
    .await;
    let root = tempfile::tempdir().unwrap();
    let cache = root.path().join("feature-flag-cache.json");
    fs::write(
        &cache,
        json!({"version":7_u64,"features":{
            "enabled":{"valueType":"boolean","defaultValue":"true"},
            "number":{"valueType":"number","defaultValue":"0x10"},
            "json":{"valueType":"json","defaultValue":"{\"x\":8}"},
            "broken":{"valueType":"json","defaultValue":"x"}
        }})
        .to_string(),
    )
    .unwrap();
    let sdk = FeatureFlagSDK::with_cache_path(Some(cache));
    assert!(sdk.is_on("enabled"));
    assert_eq!(sdk.get_feature_value("number", 0.0_f64), 16.0_f64);
    assert_eq!(
        sdk.get_feature_value("json", Value::Null),
        json!({"x":8_u64})
    );
    assert_eq!(sdk.get_feature_value("broken", 99_i64), 99_i64);
    assert_eq!(sdk.eval_feature("missing").source, EvalSource::NotFound);
    assert!(sdk.eval_feature("missing").decoded_value().is_none());
    let early = Arc::new(AtomicUsize::new(0));
    let observed = early.clone();
    let unsubscribe = sdk.on_refresh(Arc::new(move || {
        observed.fetch_add(1, Ordering::SeqCst);
    }));
    sdk.init(SdkInitOptions {
        base_url,
        user_id: Some("alice".into()),
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(sdk.is_initialized());
    assert_eq!(
        sdk.attributes().get(get_attribute_key("userId")),
        Some(json!("alice"))
    );
    let missed = Arc::new(AtomicUsize::new(0));
    let observed = missed.clone();
    sdk.on_refresh(Arc::new(move || {
        observed.fetch_add(1, Ordering::SeqCst);
    }))();
    let caught_up = Arc::new(Notify::new());
    let observed = caught_up.clone();
    let unsubscribe_late = sdk.on_refresh(Arc::new(move || observed.notify_one()));
    timeout(Duration::from_secs(3), caught_up.notified())
        .await
        .unwrap();
    assert_eq!(early.load(Ordering::SeqCst), 0);
    assert_eq!(missed.load(Ordering::SeqCst), 0);
    assert_eq!(requests.load(Ordering::SeqCst), 0);

    sdk.set_override("enabled", "false");
    assert!(!sdk.is_on("enabled"));
    assert_eq!(sdk.eval_feature("enabled").value_type, "unknown");
    assert_eq!(sdk.get_feature_value("enabled", String::new()), "false");
    sdk.destroy();
    sdk.destroy();
    assert!(!sdk.is_initialized());
    assert_eq!(sdk.get_version(), 7);
    assert_eq!(sdk.get_feature_count(), 4);
    assert!(!sdk.is_on("enabled"));
    sdk.clear_overrides();
    assert!(sdk.is_on("enabled"));
    unsubscribe();
    unsubscribe_late();
    server.abort();
}

#[test]
fn singleton_and_registry_share_the_attribute_store_and_keep_failed_collector_values() {
    let first = get_feature_flag_sdk();
    let second = get_feature_flag_sdk();
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(ATTRIBUTE_REGISTRY.len(), 11);
    assert!(std::panic::catch_unwind(|| get_attribute_key("not_registered")).is_err());
    clear_all_for_tests();
    let key = get_attribute_key("client_type");
    set_attribute(key, json!("cached"));
    register_attribute_collector(key, Box::new(|| None));
    assert_eq!(collect_all_attributes()[key], "cached");
    register_attribute_collector(key, Box::new(|| Some(json!("sdk"))));
    assert_eq!(collect_all_attributes()[key], "sdk");
    assert_eq!(get_attribute(key), second.attributes().get(key));
    unregister_attribute_collector(key);
    delete_attribute(key);
    assert!(get_attribute(key).is_none());
}

#[test]
fn batch_attribute_update_replaces_and_deletes_only_the_specified_keys() {
    let store = Store::new(HashMap::from([
        ("userId".into(), json!("previous-user")),
        ("w3Account".into(), json!("previous-account")),
        ("platform_arch".into(), json!("linux-arm64")),
    ]));

    store.update_values([
        ("userId", None),
        ("w3Account", Some(json!("next-account"))),
        ("department", Some(json!("Engineering/"))),
    ]);

    assert_eq!(
        store.collect(),
        HashMap::from([
            ("w3Account".into(), json!("next-account")),
            ("department".into(), json!("Engineering/")),
            ("platform_arch".into(), json!("linux-arm64")),
        ])
    );
}
