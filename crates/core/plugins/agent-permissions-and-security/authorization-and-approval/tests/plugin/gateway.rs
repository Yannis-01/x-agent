use authorization_and_approval_contracts::services::PolicyService;
use codeagent_plugin_authorization_and_approval::gateway::{CapabilityGateway, PolicyPlugin};
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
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
    let old = ctx
        .reflect()
        .get::<PolicyService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let held = gateway.lock().unwrap();
    assert!(old.owns_gateway(&gateway));
    drop(held);
    assert!(!old.owns_gateway(&independent));
    fiber.restart().await.unwrap();
    let current = ctx.get::<PolicyService>().unwrap();
    assert!(
        current
            .call(|current, _| current.owns_gateway(&gateway))
            .unwrap()
    );
    assert!(current.call(|current, _| current.lock().is_some()).unwrap());
    assert!(old.lock().is_none());
    fiber.dispose().await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn waiting_for_the_gateway_during_mount_does_not_block_the_runtime() {
    use codeagent_plugin_security_checks::PolicyRulesPlugin;
    use std::{
        sync::mpsc,
        time::{Duration, Instant},
    };

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let rules = ctx
        .spawn(PreparedPlugin::prepare(PolicyRulesPlugin, vec![]).unwrap())
        .await
        .unwrap();
    let gateway = Arc::new(Mutex::new(CapabilityGateway::default()));
    let locked = gateway.clone();
    let (held, acquired) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let holder = std::thread::spawn(move || {
        let _guard = locked.lock().unwrap();
        held.send(()).unwrap();
        // Bound a regressed implementation without depending on its blocked
        // Tokio thread to release this lock.
        let _ = released.recv_timeout(Duration::from_secs(3));
    });
    acquired.recv_timeout(Duration::from_secs(2)).unwrap();
    let started = Instant::now();
    let mounting =
        ctx.spawn(PreparedPlugin::prepare(PolicyPlugin::requiring_rules(), gateway).unwrap());
    tokio::pin!(mounting);
    tokio::select! {
        result = &mut mounting => panic!("mount completed while the lock was held: {result:?}"),
        () = tokio::time::sleep(Duration::from_millis(20)) => {}
    }
    assert!(started.elapsed() < Duration::from_secs(1));
    release.send(()).unwrap();
    holder.join().unwrap();
    let fiber = mounting.await.unwrap();
    fiber.dispose().await.unwrap();
    rules.dispose().await.unwrap();
}
