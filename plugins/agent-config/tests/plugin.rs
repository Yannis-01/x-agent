use agent_config::{ConfigManager, ProfilePlugin, ProfileService, PublishedProfile, UpdatePolicy};
use cordis_kernel::{FiberState, PreparedPlugin, Runtime};
use std::sync::Arc;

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
    let service = ctx.try_service::<ProfileService>().unwrap();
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
    assert!(ctx.try_service::<ProfileService>().is_err());
    assert!(service.current().is_none());
    assert!(service.rate_limits_since(before.revision).is_none());
}
