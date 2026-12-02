use super::{
    FeatureFlags, ProcessOptions, RefreshOutcome, config_from_process, process::project_client,
};
use core_contracts::feature_flags::{
    FeatureAttributes, FeatureEvaluation, FeatureSource, FeatureValueType,
};
use serde_json::json;
use std::{fs, io, net::TcpListener};

#[tokio::test]
async fn without_a_project_key_uses_the_cache_without_network_requests() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let backend = format!("http://{}", listener.local_addr().unwrap());
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("feature-flag-cache.json");
    let cache =
        r#"{"version":1,"features":{"cached":{"defaultValue":"true","valueType":"boolean"}}}"#;
    fs::write(&path, cache).unwrap();

    let client = project_client(Some(&backend), None, Some(path.clone()));
    assert!(client.has_snapshot());
    assert_eq!(
        client
            .evaluate("cached", &FeatureAttributes::new())
            .and_then(|flag| flag.decoded_value()),
        Some(json!(true))
    );
    assert_eq!(client.refresh(None, false).await, RefreshOutcome::Unchanged);
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(fs::read(&path).unwrap(), cache.as_bytes());
}

#[test]
fn malformed_remote_value_does_not_enable_a_registered_flag() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("feature-flag-cache.json");
    fs::write(
        &path,
        r#"{"version":1,"features":{"broken":{"defaultValue":"{","valueType":"json","rules":[]}}}"#,
    )
    .unwrap();
    let config = config_from_process(ProcessOptions {
        cache_path: Some(path),
        ..ProcessOptions::default()
    });
    let (flags, _) = FeatureFlags::prepare(&config);
    flags.register_feature("broken", json!(true));
    flags.register_feature("missing", json!(true));

    let attributes = FeatureAttributes::new();
    let failed = flags.evaluate("broken", &attributes, || None);
    assert_eq!(failed.source, FeatureSource::Default);
    assert!(!failed.is_on());
    assert_eq!(
        failed.into_value_or(json!({"fallback": true})),
        json!({"fallback": true})
    );
    assert!(flags.evaluate("missing", &attributes, || None).is_on());
}

#[test]
fn remote_evaluations_preserve_typed_values_sources_and_experiment_metadata() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("feature-flag-cache.json");
    fs::write(
        &path,
        json!({
            "version": 5_i64,
            "features": {
                "golden-default": {"defaultValue": "true", "valueType": "boolean"},
                "golden-force": {"defaultValue": "0", "valueType": "number", "rules": [
                    {"kind": "force", "enabled": true, "value": "42"}
                ]},
                "golden-rollout": {"defaultValue": "stable", "valueType": "string", "rules": [
                    {"kind": "rollout", "enabled": true, "coverage": 1.0_f64, "value": "preview"}
                ]},
                "golden-experiment": {"defaultValue": "control", "valueType": "string", "rules": [
                    {"kind": "experiment", "enabled": true, "experimentId": 104_i64}
                ]}
            },
            "experiments": {
                "104": {
                    "id": 104_i64,
                    "key": "golden-experiment",
                    "status": "running",
                    "valueType": "json",
                    "variations": [{"key": "treatment", "value": "{\"limit\":8}", "weight": 1.0_f64}]
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let config = config_from_process(ProcessOptions {
        cache_path: Some(path),
        ..ProcessOptions::default()
    });
    let (flags, _) = FeatureFlags::prepare(&config);
    let attributes = FeatureAttributes::from([("userId".into(), json!("golden-user"))]);

    for (key, expected) in [
        (
            "golden-default",
            FeatureEvaluation {
                value: json!(true),
                value_type: FeatureValueType::Boolean,
                source: FeatureSource::RemoteDefault,
                variant: None,
                experiment_id: None,
            },
        ),
        (
            "golden-force",
            FeatureEvaluation {
                value: json!(42_i64),
                value_type: FeatureValueType::Number,
                source: FeatureSource::Force,
                variant: None,
                experiment_id: None,
            },
        ),
        (
            "golden-rollout",
            FeatureEvaluation {
                value: json!("preview"),
                value_type: FeatureValueType::String,
                source: FeatureSource::Rollout,
                variant: None,
                experiment_id: None,
            },
        ),
        (
            "golden-experiment",
            FeatureEvaluation {
                value: json!({"limit": 8_i64}),
                value_type: FeatureValueType::Json,
                source: FeatureSource::Experiment,
                variant: Some("treatment".into()),
                experiment_id: Some("104".into()),
            },
        ),
    ] {
        assert_eq!(flags.evaluate(key, &attributes, || None), expected, "{key}");
    }
}
