use codeagent_feature_flag_runtime::FeatureFlags;
use codeagent_plugin_configuration_and_feature_flags::{
    ConfigManager, FeatureFlagsPlugin, ProfilePlugin, PublishedProfile, UpdatePolicy,
    feature_flags::{FeatureFlagsConfig, FlagHubSdk, RefreshFuture, RefreshOutcome},
};
use cordis_plugin_sdk::{FiberState, PluginRunContext, Runtime, sdk::FunctionPlugin};
use core_services::base::{
    AccountIdentity, AccountIdentityService,
    feature_flags::{
        AttributeStore, FeatureAttributes, FeatureEvaluation, FeatureFlagSdk, FeatureRegistry,
        FeatureSource, OverrideLevel, OverrideStore,
    },
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot, watch};

struct Scripted {
    refreshes: mpsc::UnboundedSender<Poll>,
}

struct Poll {
    auth_token: Option<String>,
    account_changed: bool,
    reply: oneshot::Sender<RefreshOutcome>,
}

impl FlagHubSdk for Scripted {
    fn evaluate(&self, key: &str, attrs: &FeatureAttributes) -> Option<FeatureEvaluation> {
        let result = match key {
            "preview" => json!(true),
            "context" => json!({
                "model": attrs.get("model_id"), "session": attrs.get("session_id")
            }),
            _ => return None,
        };
        Some(FeatureEvaluation::new(result, FeatureSource::Force))
    }

    fn has_snapshot(&self) -> bool {
        true
    }

    fn refresh<'a>(
        &'a self,
        auth_token: Option<&'a str>,
        account_changed: bool,
    ) -> RefreshFuture<'a> {
        Box::pin(async move {
            let (reply, result) = oneshot::channel();
            self.refreshes
                .send(Poll {
                    auth_token: auth_token.map(str::to_owned),
                    account_changed,
                    reply,
                })
                .unwrap();
            result.await.unwrap()
        })
    }
}

#[tokio::test]
async fn evaluates_injected_and_published_overrides_before_cached_rules_and_defaults() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let mut profile_manager = ConfigManager::new();
    let source = PublishedProfile::new(profile_manager.current());
    let profile = ctx
        .plugin(ProfilePlugin::new(), source.clone())
        .await
        .unwrap();
    let (refreshes, mut calls) = mpsc::unbounded_channel();
    let flags = ctx
        .plugin(
            FeatureFlagsPlugin,
            FeatureFlagsConfig {
                provider: Some(Arc::new(Scripted { refreshes })),
                process_overrides: HashMap::from([
                    ("preview".into(), json!(false)),
                    ("text".into(), json!("1")),
                    ("object".into(), json!({"limit": 7_u64})),
                ]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(flags.state().state, FiberState::Active);
    let eval = ctx.lookup_service::<FeatureFlagSdk>().unwrap();
    let overrides = ctx.lookup_service::<OverrideStore>().unwrap();
    let registry = ctx.lookup_service::<FeatureRegistry>().unwrap();
    let attrs = ctx.lookup_service::<AttributeStore>().unwrap();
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
        overrides.get_override("preview"),
        Some((json!(true), OverrideLevel::Session))
    );
    overrides.clear("preview", OverrideLevel::Session);
    assert_eq!(
        overrides.get_override("preview"),
        Some((json!(false), OverrideLevel::Process))
    );
    overrides.clear("preview", OverrideLevel::Process);
    assert_eq!(
        overrides.get_override("preview"),
        Some((json!(false), OverrideLevel::Remote))
    );
    overrides.clear("preview", OverrideLevel::Remote);
    assert_eq!(eval.eval_feature("preview").source, FeatureSource::Force);
    assert!(eval.is_on("preview"));
    let proposal = profile_manager
        .apply(
            "test",
            "feature_flags: { preview: false }",
            UpdatePolicy::HotUpdate,
        )
        .unwrap();
    source.publish(proposal.snapshot);
    assert_eq!(
        eval.eval_feature("preview").source,
        FeatureSource::Override(OverrideLevel::Remote)
    );
    assert!(!eval.is_on("preview"));
    assert!(!eval.is_on("text"));
    assert_eq!(eval.get_feature_value("text", String::new()), "1");
    assert_eq!(
        eval.get_feature_value("object", json!({})),
        json!({"limit": 7_u64})
    );
    assert_eq!(eval.get_feature_value("object", 4_i64), 4_i64);
    assert_eq!(eval.get_feature_value("missing", Some(7_i64)), Some(7_i64));
    assert_eq!(eval.eval_feature("missing").source, FeatureSource::Default);

    registry.register_feature("preview", json!(false));
    assert_eq!(
        eval.eval_feature("preview").source,
        FeatureSource::Override(OverrideLevel::Remote)
    );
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
    assert_eq!(attrs.get_attribute(model), Some(json!("m1")));
    assert_eq!(attrs.get_attribute(session), Some(json!("default session")));
    attrs.unregister_attribute_collector(model);
    attrs.delete_attribute(model);
    assert!(!attrs.collect_all_attributes().contains_key(model));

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
    assert!(ctx.lookup_service::<FeatureFlagSdk>().is_err());
    assert!(ctx.lookup_service::<AttributeStore>().is_err());
    assert!(ctx.lookup_service::<OverrideStore>().is_err());
    assert!(ctx.lookup_service::<FeatureRegistry>().is_err());
    assert!(history.changed().await.is_err());
    assert!(!eval.is_on("preview"));
    assert!(overrides.get_override("preview").is_none());
    assert!(attrs.get_attribute(session).is_none());
    profile.dispose().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn optional_fixed_interval_polls_and_dispose_cancels_pending_io() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (refreshes, mut calls) = mpsc::unbounded_channel();
    let provider = Arc::new(Scripted { refreshes });
    let poll = Duration::from_secs(300);
    let fiber = ctx
        .plugin(
            FeatureFlagsPlugin,
            FeatureFlagsConfig {
                provider: Some(provider.clone()),
                refresh_interval: Some(poll),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let initial = calls.recv().await.unwrap();
    initial.reply.send(RefreshOutcome::Unchanged).unwrap();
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

    let fiber = ctx
        .plugin(
            FeatureFlagsPlugin,
            FeatureFlagsConfig {
                provider: Some(provider),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    calls
        .recv()
        .await
        .unwrap()
        .reply
        .send(RefreshOutcome::Unchanged)
        .unwrap();
    assert!(tokio::time::timeout(poll * 3, calls.recv()).await.is_err());
    fiber.dispose().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn account_changes_retry_the_full_refresh_until_a_snapshot_is_confirmed() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (account, view) = watch::channel(AccountIdentity::default());
    let identity = ctx
        .plugin(
            FunctionPlugin::new("test identity", move |ctx: PluginRunContext, _: Arc<()>| {
                let view = view.clone();
                async move {
                    ctx.provide(Arc::new(AccountIdentityService::new(view)))?;
                    Ok::<_, cordis_plugin_sdk::ResourceError>(())
                }
            }),
            (),
        )
        .await
        .unwrap();
    let (refreshes, mut calls) = mpsc::unbounded_channel();
    let interval = Duration::from_secs(300);
    let flags = ctx
        .plugin(
            FeatureFlagsPlugin,
            FeatureFlagsConfig {
                provider: Some(Arc::new(Scripted { refreshes })),
                refresh_interval: Some(interval),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let first = calls.recv().await.unwrap();
    assert!(!first.account_changed);
    assert!(first.auth_token.is_none());
    first.reply.send(RefreshOutcome::Unchanged).unwrap();
    account.send_replace(AccountIdentity::new(
        "new".into(),
        String::new(),
        Some("fixture".into()),
    ));
    let poll = tokio::time::timeout(Duration::from_secs(1), calls.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(poll.account_changed);
    assert_eq!(poll.auth_token.as_deref(), Some("fixture"));
    poll.reply.send(RefreshOutcome::Unavailable).unwrap();

    let retry = tokio::time::timeout(interval * 2, calls.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        retry.account_changed,
        "same-version requests must still reload the new account's configuration"
    );
    assert_eq!(retry.auth_token.as_deref(), Some("fixture"));
    retry.reply.send(RefreshOutcome::Unchanged).unwrap();
    let scheduled = tokio::time::timeout(interval * 2, calls.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(!scheduled.account_changed);
    assert_eq!(scheduled.auth_token.as_deref(), Some("fixture"));
    flags.dispose().await.unwrap();
    identity.dispose().await.unwrap();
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
            provider: Some(Arc::new(Scripted { refreshes })),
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
    let first = tokio::time::timeout(Duration::from_secs(1), calls.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.auth_token.as_deref(), Some("new-fixture-token"));
    assert!(first.account_changed);
    refresh.abort();
    assert!(refresh.await.unwrap_err().is_cancelled());
}
