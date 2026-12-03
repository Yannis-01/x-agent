use super::*;
use codeagent_plugin_configuration_and_feature_flags::{ConfigManager, UpdatePolicy};
use cordis_rs::sdk::PropertyContextExt as _;
use cordis_rs::{PreparedPlugin, Runtime};

#[test]
fn exhausted_bucket_observes_only_one_rejection_until_its_retry_window_reopens() {
    let mut bucket = TokenBucket::new(&RateLimit {
        token_bucket_capacity: 1,
        token_bucket_refill_per_second: 1,
    })
    .unwrap();
    let now = Instant::now();
    assert_eq!(bucket.admit(now), Ok(()));
    assert_eq!(bucket.admit(now), Err(AdmitError::Exhausted(1)));
    let sample = bucket.observe_exhaustion(1).unwrap();
    assert_eq!(sample.capacity, 1);
    assert_eq!(sample.remaining_millitokens, 0);
    assert_eq!(sample.refill_per_second, 1);
    assert!(bucket.observe_exhaustion(1).is_none());
    let later = now + Duration::from_secs(1);
    assert_eq!(bucket.admit(later), Ok(()));
    assert_eq!(bucket.admit(later), Err(AdmitError::Exhausted(1)));
    assert!(bucket.observe_exhaustion(1).is_some());
}

#[tokio::test]
async fn managed_bucket_reads_hot_updates_and_refuses_retired_profile() {
    let mut manager = ConfigManager::new();
    let publication = PublishedProfile::new(manager.current());
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let plugin = PreparedPlugin::prepare(
        codeagent_plugin_configuration_and_feature_flags::ProfilePlugin::new(),
        publication.clone(),
    )
    .unwrap();
    let fiber = ctx.spawn(plugin).await.unwrap();
    let service = ctx
        .reflect()
        .get::<ProfileService>(cordis_rs::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let mut bucket = TokenBucket::new(&RateLimit::default())
        .unwrap()
        .with_managed_profile(service)
        .unwrap();
    let smaller = manager
        .apply(
            "test",
            "rate_limit: { token_bucket_capacity: 1 }",
            UpdatePolicy::HotUpdate,
        )
        .unwrap();
    publication.publish(smaller.snapshot);
    let published_at = publication.rate_limits_since(1).last_change_at.unwrap();
    assert_eq!(bucket.admit(published_at), Ok(()));
    assert_eq!(bucket.admit(published_at), Err(AdmitError::Exhausted(1)));
    let mut maintenance = bucket.clone();
    maintenance.freeze_profile();

    fiber.dispose().await.unwrap();
    assert_eq!(
        bucket.admit(published_at),
        Err(AdmitError::ProfileUnavailable)
    );
    let later = published_at + std::time::Duration::from_secs(1);
    assert_eq!(maintenance.admit(later), Ok(()));
    assert_eq!(maintenance.admit(later), Err(AdmitError::Exhausted(1)));
}

#[test]
fn idle_bucket_applies_an_intervening_shrink_before_rollback() {
    let mut manager = ConfigManager::new();
    let profile = PublishedProfile::new(manager.current());
    let mut idle = TokenBucket::new(&RateLimit::default())
        .unwrap()
        .with_profile(profile.clone());
    let shrink = manager
        .apply(
            "test",
            "rate_limit: { token_bucket_capacity: 2 }",
            UpdatePolicy::HotUpdate,
        )
        .unwrap();
    profile.publish(shrink.snapshot);
    let restored = manager.rollback(UpdatePolicy::HotUpdate).unwrap();
    profile.publish(restored.snapshot);

    let last = profile
        .rate_limits_since(1)
        .changes
        .unwrap()
        .pop()
        .unwrap()
        .at;
    assert_eq!(idle.admit(last), Ok(()));
    assert_eq!(idle.admit(last), Ok(()));
    assert_eq!(idle.admit(last), Err(AdmitError::Exhausted(1)));
}

#[test]
fn expired_rate_history_never_restores_unverifiable_tokens() {
    let mut manager = ConfigManager::new();
    let profile = PublishedProfile::new(manager.current());
    let mut idle = TokenBucket::new(&RateLimit::default())
        .unwrap()
        .with_profile(profile.clone());
    for capacity in [2, 20].into_iter().cycle().take(65) {
        let update = manager
            .apply(
                "test",
                &format!("rate_limit: {{ token_bucket_capacity: {capacity} }}"),
                UpdatePolicy::HotUpdate,
            )
            .unwrap();
        profile.publish(update.snapshot);
    }
    let current = profile.current().revision;
    let last = profile
        .rate_limits_since(current - 1)
        .changes
        .unwrap()
        .pop()
        .unwrap()
        .at;
    assert!(profile.rate_limits_since(1).changes.is_none());
    assert_eq!(idle.admit(last), Err(AdmitError::Exhausted(1)));
}

#[test]
fn a_request_timestamp_before_publication_never_backdates_a_faster_refill() {
    let mut manager = ConfigManager::new();
    manager
        .apply(
            "test",
            "rate_limit: { token_bucket_refill_per_second: 1 }",
            UpdatePolicy::HotUpdate,
        )
        .unwrap();
    let profile = PublishedProfile::new(manager.current());
    let mut bucket = TokenBucket::new(&profile.current().profile.rate_limit)
        .unwrap()
        .with_profile(profile.clone());
    let update = manager
        .apply(
            "test",
            "rate_limit: { token_bucket_refill_per_second: 100 }",
            UpdatePolicy::HotUpdate,
        )
        .unwrap();
    profile.publish(update.snapshot);
    let published_at = profile.rate_limits_since(2).last_change_at.unwrap();
    let request_time = published_at - std::time::Duration::from_millis(50);
    bucket.updated = request_time;
    bucket.remaining = 0;
    assert_eq!(bucket.admit(request_time), Err(AdmitError::Exhausted(1)));
    assert_eq!(bucket.admit(published_at), Err(AdmitError::Exhausted(1)));
    assert_eq!(
        bucket.admit(published_at + std::time::Duration::from_millis(10)),
        Ok(())
    );
}
