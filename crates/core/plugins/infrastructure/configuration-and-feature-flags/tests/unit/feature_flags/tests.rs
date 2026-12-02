use super::{
    FeatureFlags, FeatureFlagsConfig, FlagHubSdk, ProcessOptions, RefreshFuture, RefreshOutcome,
    config_from_process,
};
use core_contracts::feature_flags::{
    FeatureAttributes, FeatureEvaluation, FeatureSource, FeatureValueType,
};
use core_contracts::identity::AccountIdentity;
use serde_json::json;
use std::{fs, sync::Arc, time::Duration};
use tokio::sync::{mpsc, watch};

struct RecordRefresh(mpsc::UnboundedSender<(Option<String>, bool)>);

impl FlagHubSdk for RecordRefresh {
    fn evaluate(&self, _: &str, _: &FeatureAttributes) -> Option<FeatureEvaluation> {
        None
    }

    fn has_snapshot(&self) -> bool {
        false
    }

    fn refresh<'a>(
        &'a self,
        auth_token: Option<&'a str>,
        account_changed: bool,
    ) -> RefreshFuture<'a> {
        Box::pin(async move {
            self.0
                .send((auth_token.map(str::to_owned), account_changed))
                .unwrap();
            RefreshOutcome::Unchanged
        })
    }
}

#[tokio::test]
async fn account_update_before_first_poll_uses_new_credential_and_full_reload() {
    let (account, view) = watch::channel(AccountIdentity::new(
        "old".into(),
        String::new(),
        Some("old-fixture-token".into()),
    ));
    let (refreshes, mut calls) = mpsc::unbounded_channel();
    let (_flags, refresh) = FeatureFlags::prepare(
        &FeatureFlagsConfig {
            provider: Some(Arc::new(RecordRefresh(refreshes))),
            ..Default::default()
        },
        Some(view),
    );
    account.send_replace(AccountIdentity::new(
        "new".into(),
        String::new(),
        Some("new-fixture-token".into()),
    ));
    let refresh = tokio::spawn(refresh.unwrap());
    let (auth_token, account_changed) = tokio::time::timeout(Duration::from_secs(1), calls.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(auth_token.as_deref(), Some("new-fixture-token"));
    assert!(account_changed);
    refresh.abort();
    assert!(refresh.await.unwrap_err().is_cancelled());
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
    let (flags, _) = FeatureFlags::prepare(&config, None);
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
    let (flags, _) = FeatureFlags::prepare(&config, None);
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
