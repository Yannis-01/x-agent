use super::published_service;
use codeagent_plugin_configuration_and_feature_flags::{
    FeatureFlagsPlugin, feature_flags::FeatureFlagsConfig,
};
use configuration_and_feature_flags_contracts::services::feature_flags::{
    AttributeStore, FeatureAttributes, FeatureEvaluation, FeatureFlagProvider, FeatureFlagSdk,
    FeatureRegistry, FeatureSource, OverrideLevel, OverrideStore, RefreshFuture, RefreshOutcome,
};
use cordis_plugin_sdk::{Context, FiberHandle, FiberState, PreparedPlugin, Runtime};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};

struct Scripted {
    refreshes: mpsc::UnboundedSender<Poll>,
}

struct Poll {
    reply: oneshot::Sender<RefreshOutcome>,
}

impl FeatureFlagProvider for Scripted {
    fn evaluate(&self, key: &str, attrs: &FeatureAttributes) -> Option<FeatureEvaluation> {
        let result = match key {
            "preview" => json!(true),
            "attributes" => json!(attrs),
            "context" => json!({
                "model": attrs.get("model_id"), "session": attrs.get("session_id")
            }),
            "invalid" => return Some(FeatureEvaluation::default()),
            _ => return None,
        };
        Some(FeatureEvaluation::new(result, FeatureSource::Force))
    }

    fn has_snapshot(&self) -> bool {
        true
    }

    fn refresh<'a>(&'a self, can_publish: &'a (dyn Fn() -> bool + Sync)) -> RefreshFuture<'a> {
        Box::pin(async move {
            let (reply, result) = oneshot::channel();
            self.refreshes.send(Poll { reply }).unwrap();
            let outcome = result.await.unwrap();
            if can_publish() {
                outcome
            } else {
                RefreshOutcome::Retained
            }
        })
    }
}

async fn mount_feature_flags(context: &Context, config: FeatureFlagsConfig) -> FiberHandle {
    let plugin = PreparedPlugin::prepare(FeatureFlagsPlugin, config).unwrap();
    context.spawn(plugin).await.unwrap()
}

fn observed_attributes(eval: &FeatureFlagSdk) -> FeatureAttributes {
    eval.get_feature_value("attributes", FeatureAttributes::new())
}

#[tokio::test]
async fn evaluates_in_memory_overrides_before_cached_rules_and_defaults() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (refreshes, mut calls) = mpsc::unbounded_channel();
    let flags = mount_feature_flags(
        &ctx,
        FeatureFlagsConfig {
            provider: Some(Arc::new(Scripted { refreshes })),
            process_overrides: HashMap::from([
                ("preview".into(), json!(false)),
                ("text".into(), json!("1")),
                ("true_text".into(), json!("true")),
                ("object".into(), json!({"limit": 7_u64})),
            ]),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(flags.state().state, FiberState::Active);
    let eval = published_service::<FeatureFlagSdk>(&ctx);
    let overrides = published_service::<OverrideStore>(&ctx);
    let registry = published_service::<FeatureRegistry>(&ctx);
    let attrs = published_service::<AttributeStore>(&ctx);
    let refresh = tokio::time::timeout(Duration::from_secs(1), calls.recv())
        .await
        .unwrap()
        .unwrap();

    assert_eq!(
        eval.eval_feature("preview").source,
        FeatureSource::Override(OverrideLevel::Process)
    );
    assert!(!eval.is_on("preview"));
    overrides.set("preview", json!(true), OverrideLevel::Session);
    overrides.set("preview", json!(false), OverrideLevel::Remote);
    assert_eq!(
        eval.eval_feature("preview"),
        FeatureEvaluation::new(json!(true), FeatureSource::Override(OverrideLevel::Session))
    );
    overrides.clear("preview", OverrideLevel::Session);
    assert_eq!(
        eval.eval_feature("preview"),
        FeatureEvaluation::new(
            json!(false),
            FeatureSource::Override(OverrideLevel::Process)
        )
    );
    overrides.clear("preview", OverrideLevel::Process);
    assert_eq!(
        eval.eval_feature("preview"),
        FeatureEvaluation::new(json!(false), FeatureSource::Override(OverrideLevel::Remote))
    );
    assert!(!eval.is_on("preview"));
    overrides.clear("preview", OverrideLevel::Remote);
    assert_eq!(eval.eval_feature("preview").source, FeatureSource::Force);
    assert!(eval.is_on("preview"));
    assert!(!eval.is_on("text"));
    assert!(eval.is_on("true_text"));
    assert_eq!(eval.get_feature_value("text", String::new()), "1");
    assert_eq!(
        eval.get_feature_value("object", json!({})),
        json!({"limit": 7_u64})
    );
    assert_eq!(eval.get_feature_value("object", 4_i64), 4_i64);
    assert_eq!(eval.get_feature_value("missing", Some(7_i64)), Some(7_i64));
    assert_eq!(eval.eval_feature("missing").source, FeatureSource::Default);
    assert!(!eval.is_on("missing"));
    registry.register_feature("invalid", json!(true));
    assert!(!eval.is_on("invalid"));
    assert_eq!(
        eval.get_feature_value("invalid", "fallback".to_owned()),
        "fallback"
    );

    registry.register_feature("preview", json!(false));
    assert_eq!(eval.eval_feature("preview").source, FeatureSource::Force);
    registry.register_feature("registered", json!(true));
    assert!(eval.is_on("registered"));
    assert_eq!(
        eval.eval_feature("registered"),
        FeatureEvaluation::new(json!(true), FeatureSource::Default)
    );
    assert!(!eval.get_feature_value("registered", false));
    overrides.set("registered", json!(false), OverrideLevel::Process);
    assert!(!eval.is_on("registered"));
    overrides.clear("registered", OverrideLevel::Process);
    assert!(eval.is_on("registered"));
    registry.register_feature("registered", json!(false));
    assert!(!eval.is_on("registered"));
    registry.unregister_feature("registered");
    assert_eq!(eval.eval_feature("registered").value, Value::Null);

    let samples = Arc::new(AtomicUsize::new(0));
    let collector_samples = samples.clone();
    let model = attrs.get_attribute_key("model_id").unwrap();
    let session = attrs.get_attribute_key("session_id").unwrap();
    assert!(attrs.get_attribute_key("modelId").is_err());
    attrs.register_attribute_collector(model, move || {
        (collector_samples.fetch_add(1, Ordering::SeqCst) == 0).then(|| json!("m1"))
    });
    attrs.set_attribute(session, json!("default session"));
    assert_eq!(
        eval.get_feature_value("context", Value::Null),
        json!({
            "model": "m1", "session": "default session"
        })
    );
    assert_eq!(
        eval.get_feature_value_with(
            "context",
            Value::Null,
            &FeatureAttributes::from([
                (session.into(), json!("request session")),
                (model.into(), json!("request model"))
            ])
        ),
        json!({"model": "request model", "session": "request session"})
    );
    let values = observed_attributes(&eval);
    assert_eq!(values[model], "m1");
    assert_eq!(values[session], "default session");
    attrs.unregister_attribute_collector(model);
    attrs.delete_attribute(model);
    assert!(!observed_attributes(&eval).contains_key(model));

    let mut history = eval.subscribe();
    history.changed().await.unwrap();
    assert_eq!(*history.borrow_and_update(), 1);
    refresh.reply.send(RefreshOutcome::Updated).unwrap();
    tokio::time::timeout(Duration::from_secs(1), history.changed())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*history.borrow_and_update(), 2);
    let mut late = eval.subscribe();
    late.changed().await.unwrap();
    assert_eq!(*late.borrow_and_update(), 2);
    assert!(!late.has_changed().unwrap());

    flags.dispose().await.unwrap();
    assert!(ctx.get::<FeatureFlagSdk>().is_err());
    assert!(ctx.get::<AttributeStore>().is_err());
    assert!(ctx.get::<OverrideStore>().is_err());
    assert!(ctx.get::<FeatureRegistry>().is_err());
    assert!(history.changed().await.is_err());
    assert!(!eval.is_on("preview"));
    assert_eq!(eval.eval_feature("preview"), FeatureEvaluation::default());
    assert!(observed_attributes(&eval).is_empty());
}

#[tokio::test]
async fn without_a_provider_serves_local_flags_until_generation_retires() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let fiber = mount_feature_flags(
        &ctx,
        FeatureFlagsConfig {
            process_overrides: HashMap::from([("process".into(), json!(true))]),
            ..Default::default()
        },
    )
    .await;
    let flags = published_service::<FeatureFlagSdk>(&ctx);
    let registry = published_service::<FeatureRegistry>(&ctx);
    assert!(ctx.get::<AttributeStore>().is_ok());
    assert!(ctx.get::<OverrideStore>().is_ok());
    let mut updates = flags.subscribe();
    assert_eq!(*updates.borrow(), 0);
    assert!(!updates.has_changed().unwrap());
    assert!(flags.is_on("process"));
    registry.register_feature("registered", json!(true));
    assert!(flags.is_on("registered"));
    assert_eq!(flags.eval_feature("missing"), FeatureEvaluation::default());

    fiber.dispose().await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(1), updates.changed())
            .await
            .unwrap()
            .is_err()
    );
    assert_eq!(flags.eval_feature("process"), FeatureEvaluation::default());
}

#[tokio::test]
async fn retained_services_reject_reads_and_writes_after_disposal() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (refreshes, _calls) = mpsc::unbounded_channel();
    let retired = mount_feature_flags(
        &ctx,
        FeatureFlagsConfig {
            provider: Some(Arc::new(Scripted {
                refreshes: refreshes.clone(),
            })),
            ..Default::default()
        },
    )
    .await;
    let old_eval = published_service::<FeatureFlagSdk>(&ctx);
    let old_overrides = published_service::<OverrideStore>(&ctx);
    let old_registry = published_service::<FeatureRegistry>(&ctx);
    let old_attrs = published_service::<AttributeStore>(&ctx);
    let mut old_subscription = old_eval.subscribe();

    old_overrides.set("protected", json!(true), OverrideLevel::Session);
    old_registry.register_feature("registered", json!(true));
    old_attrs.set_attribute("model_id", json!("old model"));
    old_attrs.register_attribute_collector("session_id", || Some(json!("old session")));
    assert_eq!(
        old_eval.eval_feature("missing"),
        FeatureEvaluation::default()
    );
    assert!(old_eval.is_on("registered"));
    assert_eq!(
        old_eval.eval_feature("protected"),
        FeatureEvaluation::new(json!(true), FeatureSource::Override(OverrideLevel::Session))
    );
    let values = observed_attributes(&old_eval);
    assert_eq!(values["model_id"], "old model");
    assert_eq!(values["session_id"], "old session");
    let deadline = Duration::from_secs(1);
    tokio::time::timeout(deadline, old_subscription.changed())
        .await
        .unwrap()
        .unwrap();

    retired.dispose().await.unwrap();
    assert_eq!(
        old_eval.eval_feature("protected"),
        FeatureEvaluation::default()
    );
    assert_eq!(
        old_eval.eval_feature("registered"),
        FeatureEvaluation::default()
    );
    let replacement = mount_feature_flags(
        &ctx,
        FeatureFlagsConfig {
            provider: Some(Arc::new(Scripted { refreshes })),
            ..Default::default()
        },
    )
    .await;
    let eval = published_service::<FeatureFlagSdk>(&ctx);
    let overrides = published_service::<OverrideStore>(&ctx);
    let registry = published_service::<FeatureRegistry>(&ctx);
    let attrs = published_service::<AttributeStore>(&ctx);
    overrides.set("protected", json!(false), OverrideLevel::Session);
    registry.register_feature("registered", json!(true));
    attrs.set_attribute("model_id", json!("new model"));
    attrs.set_attribute("client_type", json!("cli"));
    attrs.register_attribute_collector("session_id", || Some(json!("new session")));

    old_overrides.set("stale", json!(true), OverrideLevel::Session);
    old_overrides.clear("protected", OverrideLevel::Session);
    old_registry.register_feature("stale_default", json!(true));
    old_registry.unregister_feature("registered");
    old_attrs.set_attribute("model_id", json!("stale model"));
    old_attrs.delete_attribute("client_type");
    let retained = Arc::new(json!("stale collector"));
    let captured = Arc::clone(&retained);
    old_attrs.register_attribute_collector("entry_point", move || Some(captured.as_ref().clone()));
    old_attrs.unregister_attribute_collector("session_id");

    assert_eq!(Arc::strong_count(&retained), 1);
    assert!(!old_eval.is_on("protected"));
    assert_eq!(
        old_eval.get_feature_value("protected", "fallback".to_owned()),
        "fallback"
    );
    assert_eq!(
        old_eval.eval_feature("registered"),
        FeatureEvaluation::default()
    );
    assert_eq!(old_eval.eval_feature("stale"), FeatureEvaluation::default());
    assert_eq!(
        old_eval.eval_feature("attributes"),
        FeatureEvaluation::default()
    );
    assert!(
        tokio::time::timeout(deadline, old_subscription.changed())
            .await
            .unwrap()
            .is_err()
    );
    assert!(
        tokio::time::timeout(deadline, old_eval.subscribe().changed())
            .await
            .unwrap()
            .is_err()
    );

    assert_eq!(eval.eval_feature("stale"), FeatureEvaluation::default());
    assert_eq!(
        eval.eval_feature("protected"),
        FeatureEvaluation::new(
            json!(false),
            FeatureSource::Override(OverrideLevel::Session)
        )
    );
    assert!(eval.is_on("registered"));
    assert!(!eval.is_on("stale_default"));
    let values = observed_attributes(&eval);
    assert_eq!(values["model_id"], "new model");
    assert_eq!(values["client_type"], "cli");
    assert_eq!(values["session_id"], "new session");
    assert!(!values.contains_key("entry_point"));
    replacement.dispose().await.unwrap();
}

#[tokio::test]
async fn attribute_collectors_isolate_panics_during_provider_evaluation() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (refreshes, _calls) = mpsc::unbounded_channel();
    let flags = mount_feature_flags(
        &ctx,
        FeatureFlagsConfig {
            provider: Some(Arc::new(Scripted { refreshes })),
            ..Default::default()
        },
    )
    .await;
    let eval = published_service::<FeatureFlagSdk>(&ctx);
    let attrs = published_service::<AttributeStore>(&ctx);
    let model = attrs.get_attribute_key("model_id").unwrap();
    let session = attrs.get_attribute_key("session_id").unwrap();
    let model_samples = AtomicUsize::new(0);
    attrs.register_attribute_collector(model, move || {
        if model_samples.fetch_add(1, Ordering::Relaxed) == 0 {
            Some(json!("first model"))
        } else {
            panic!("fixture model collector failed");
        }
    });
    let sessions = AtomicUsize::new(0);
    attrs.register_attribute_collector(session, move || {
        Some(json!(sessions.fetch_add(1, Ordering::Relaxed)))
    });

    let first = observed_attributes(&eval);
    assert_eq!(first.get(model), Some(&json!("first model")));
    assert_eq!(first.get(session), Some(&json!(0_u64)));
    assert_eq!(
        eval.get_feature_value("context", Value::Null),
        json!({"model": "first model", "session": 1_u64})
    );
    let after_panic = observed_attributes(&eval);
    assert_eq!(after_panic.get(model), Some(&json!("first model")));
    assert_eq!(after_panic.get(session), Some(&json!(2_u64)));
    flags.dispose().await.unwrap();
}

#[tokio::test]
async fn attribute_mutations_and_collectors_share_a_value_table() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (refreshes, _calls) = mpsc::unbounded_channel();
    let flags = mount_feature_flags(
        &ctx,
        FeatureFlagsConfig {
            provider: Some(Arc::new(Scripted { refreshes })),
            ..Default::default()
        },
    )
    .await;
    let eval = published_service::<FeatureFlagSdk>(&ctx);
    let attrs = published_service::<AttributeStore>(&ctx);
    let model = attrs.get_attribute_key("model_id").unwrap();
    let session = attrs.get_attribute_key("session_id").unwrap();
    let initial = observed_attributes(&eval);
    assert!(!initial.contains_key(model));
    assert!(!initial.contains_key(session));

    attrs.set_attribute(model, json!("configured-model"));
    assert_eq!(
        observed_attributes(&eval).get(model),
        Some(&json!("configured-model"))
    );
    attrs.register_attribute_collector(session, || Some(json!("fixture-session")));
    let updated = observed_attributes(&eval);
    assert_eq!(updated.get(model), Some(&json!("configured-model")));
    assert_eq!(updated.get(session), Some(&json!("fixture-session")));

    attrs.unregister_attribute_collector(session);
    attrs.delete_attribute(session);
    assert!(!observed_attributes(&eval).contains_key(session));
    flags.dispose().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn optional_fixed_interval_polls_and_dispose_cancels_pending_io() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (refreshes, mut calls) = mpsc::unbounded_channel();
    let provider = Arc::new(Scripted { refreshes });
    let poll = Duration::from_secs(300);
    let fiber = mount_feature_flags(
        &ctx,
        FeatureFlagsConfig {
            provider: Some(provider.clone()),
            refresh_interval: Some(poll),
            ..Default::default()
        },
    )
    .await;
    let initial = calls.recv().await.unwrap();
    initial.reply.send(RefreshOutcome::Retained).unwrap();
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(269)).await;
    assert!(calls.try_recv().is_err());
    let scheduled = tokio::time::timeout(Duration::from_secs(62), calls.recv())
        .await
        .unwrap()
        .unwrap();
    fiber.dispose().await.unwrap();
    assert!(
        scheduled.reply.send(RefreshOutcome::Updated).is_err(),
        "old refresh outlived the Cordis fiber"
    );

    for refresh_interval in [None, Some(Duration::ZERO)] {
        let fiber = mount_feature_flags(
            &ctx,
            FeatureFlagsConfig {
                provider: Some(provider.clone()),
                refresh_interval,
                ..Default::default()
            },
        )
        .await;
        calls
            .recv()
            .await
            .unwrap()
            .reply
            .send(RefreshOutcome::Retained)
            .unwrap();
        assert!(tokio::time::timeout(poll * 3, calls.recv()).await.is_err());
        fiber.dispose().await.unwrap();
    }
}
