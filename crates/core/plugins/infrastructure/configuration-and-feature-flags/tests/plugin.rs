use codeagent_plugin_configuration_and_feature_flags::{
    ConfigManager, ProfilePlugin, ProfileService, PublishedProfile, UpdatePolicy,
};
use cordis_plugin_sdk::{FiberState, PreparedPlugin, Runtime};
use std::sync::Arc;

#[path = "plugin/feature_flags.rs"]
mod feature_flags;

#[tokio::test]
async fn observes_the_original_profile_publication_until_retirement() {
    let mut manager = ConfigManager::new();
    let before = manager.current();
    let publication = PublishedProfile::new(before.clone());
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let plugin = PreparedPlugin::prepare(ProfilePlugin::new(), publication.clone()).unwrap();
    let fiber = ctx.spawn(plugin).await.unwrap();
    assert_eq!(fiber.state().state, FiberState::Active);
    let service = ctx.lookup_service::<ProfileService>().unwrap();
    assert!(Arc::ptr_eq(&service.current().unwrap(), &before));

    let later = manager
        .apply(
            "test",
            "rate_limit: { token_bucket_capacity: 21 }",
            UpdatePolicy::HotUpdate,
        )
        .unwrap()
        .snapshot;
    publication.publish(later.clone());
    assert!(Arc::ptr_eq(&service.current().unwrap(), &later));
    let rates = service.rate_limits_since(before.revision).unwrap();
    assert_eq!(rates.revision, later.revision);
    assert_eq!(rates.changes.unwrap().len(), 1);

    fiber.dispose().await.unwrap();
    assert!(ctx.lookup_service::<ProfileService>().is_err());
    assert!(service.current().is_none());
    assert!(service.rate_limits_since(before.revision).is_none());
}

#[tokio::test]
async fn publication_identity_is_bound_to_the_actual_channel_not_its_snapshot() {
    use core_services::base::ProfileView;
    let mut manager = ConfigManager::new();
    let original = manager.current();
    let publication = PublishedProfile::new(original.clone());
    let genuine = ProfileView::from(&publication);
    let (_unrelated, receiver) = tokio::sync::watch::channel(original.clone());
    let unrelated = ProfileView::new(receiver);
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let fiber = ctx
        .spawn(PreparedPlugin::prepare(ProfilePlugin, publication.clone()).unwrap())
        .await
        .unwrap();
    let service = ctx.lookup_service::<ProfileService>().unwrap();
    assert!(Arc::ptr_eq(&genuine.current(), &unrelated.current()));
    assert!(service.owns_publication(genuine.clone()));
    assert!(!service.owns_publication(unrelated.clone()));
    let mut updates = genuine.subscribe();
    let next = manager
        .apply(
            "test",
            "rate_limit: { token_bucket_capacity: 23 }",
            UpdatePolicy::HotUpdate,
        )
        .unwrap()
        .snapshot;
    publication.publish(next.clone());
    updates.changed().await.unwrap();
    assert!(Arc::ptr_eq(&updates.borrow(), &next));
    assert!(Arc::ptr_eq(&unrelated.current(), &original));
    assert!(!genuine.subscribe().has_changed().unwrap());
    fiber.dispose().await.unwrap();
}
