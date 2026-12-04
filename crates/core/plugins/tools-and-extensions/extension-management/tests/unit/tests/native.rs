use super::package::{archive, signed_fixture};
use crate::{HostCompatibility, ManagedPluginError, PluginManagerPlugin, PluginManagerService};
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use std::sync::Arc;

#[tokio::test]
async fn mounted_manager_routes_only_an_admitted_and_ready_verified_version() {
    let rt = Runtime::new(tokio::runtime::Handle::current());
    let ctx = rt.context();
    let manager = ctx
        .spawn(PreparedPlugin::prepare(PluginManagerPlugin, HostCompatibility::default()).unwrap())
        .await
        .unwrap();
    let service = ctx.get::<PluginManagerService>().unwrap();
    let (manifest, checksums, signature, trust) = signed_fixture();
    let bytes = archive(&[
        ("worker.exe", b"fixture only"),
        ("signature.sig", &signature),
        ("manifest.yaml", manifest.as_bytes()),
        ("checksums.json", &checksums),
    ]);
    let package = service
        .call(|service, _| service.verify_package(&bytes, &trust))
        .unwrap()
        .unwrap();
    let mut router = service
        .call(|service, _| service.new_router())
        .unwrap()
        .unwrap();
    let id = &package.plugin().manifest.plugin_id;
    let version = &package.plugin().manifest.plugin_version;

    router.register_verified_package(&package).unwrap();
    assert!(router.promote(id, version).is_err());
    router.start(id, version).unwrap();
    router.confirm_ready(id, version).unwrap();
    router.promote(id, version).unwrap();
    assert_eq!(&router.pin_turn("turn-a", &[id]).unwrap()[id], version);

    manager.dispose().await.unwrap();
}

#[tokio::test]
async fn routed_selection_stays_pinned_but_retired_managers_grant_no_new_selection() {
    let rt = Runtime::new(tokio::runtime::Handle::current());
    let ctx = rt.context();
    let manager = ctx
        .spawn(PreparedPlugin::prepare(PluginManagerPlugin, HostCompatibility::default()).unwrap())
        .await
        .unwrap();
    let service = ctx
        .reflect()
        .get::<PluginManagerService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let mut active = Arc::new("v1");
    let first = service.select_route(|| active.clone()).unwrap();
    active = Arc::new("v2");
    assert_eq!(*service.select_route(|| active.clone()).unwrap(), "v2");
    assert_eq!(*first, "v1");

    manager.dispose().await.unwrap();
    let replacement = ctx
        .spawn(PreparedPlugin::prepare(PluginManagerPlugin, HostCompatibility::default()).unwrap())
        .await
        .unwrap();
    assert!(matches!(
        service.select_route(|| panic!("the retired generation must not inspect routes")),
        Err(ManagedPluginError::Unavailable)
    ));
    assert_eq!(*first, "v1");
    assert_eq!(
        *ctx.get::<PluginManagerService>()
            .unwrap()
            .call(|manager, _| manager.select_route(|| active.clone()))
            .unwrap()
            .unwrap(),
        "v2"
    );
    replacement.dispose().await.unwrap();
}

#[tokio::test]
async fn selection_waiting_for_the_route_table_cannot_escape_retirement() {
    let rt = Runtime::new(tokio::runtime::Handle::current());
    let ctx = rt.context();
    let manager = ctx
        .spawn(PreparedPlugin::prepare(PluginManagerPlugin, HostCompatibility::default()).unwrap())
        .await
        .unwrap();
    // Do not pin the publication: the backend must recheck retirement after the route lock opens.
    let service = ctx
        .reflect()
        .get::<PluginManagerService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let (started, selecting) = tokio::sync::oneshot::channel();
    let (release, locked) = std::sync::mpsc::channel();
    let pending = tokio::task::spawn_blocking(move || {
        service.select_route(|| {
            started.send(()).unwrap();
            locked.recv().unwrap();
            "v1"
        })
    });
    selecting.await.unwrap();
    manager.dispose().await.unwrap();
    release.send(()).unwrap();
    assert!(matches!(
        pending.await.unwrap(),
        Err(ManagedPluginError::Unavailable)
    ));
}
