use agent_capability_gateway::{CapabilityGateway, PolicyPlugin};
use agent_service_contracts::PolicyService;
use cordis_kernel::{PreparedPlugin, Runtime};
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn state_identity_tracks_the_actual_gateway_and_old_generations_stay_closed() {
    let gateway = Arc::new(Mutex::new(CapabilityGateway::default()));
    let independent = Arc::new(Mutex::new(gateway.lock().unwrap().clone()));
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let fiber = ctx
        .spawn(PreparedPlugin::prepare(PolicyPlugin::default(), gateway.clone()).unwrap())
        .await
        .unwrap();
    let old = ctx.try_service::<PolicyService>().unwrap();
    assert!(old.owns_gateway(&gateway));
    assert!(!old.owns_gateway(&independent));
    fiber.restart().await.unwrap();
    let current = ctx.try_service::<PolicyService>().unwrap();
    assert!(current.owns_gateway(&gateway));
    assert!(current.lock().is_some());
    assert!(old.lock().is_none());
    fiber.dispose().await.unwrap();
}
