use codeagent_plugin_core_primitives::{CorePrimitivesPlugin, Factory};
use cordis_plugin_sdk::Runtime;
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use core_runtime_services::CorePrimitivesService;
use std::time::Duration;
#[tokio::test]
async fn scope_retirement_rejects_new_mounts_and_drains_an_admitted_mount() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let activation = Factory
        .activate(&ctx, CorePrimitivesPlugin, Default::default())
        .await
        .unwrap();
    // Retain a value snapshot to test the backend after Cordis withdrawal.
    let service = ctx
        .get::<CorePrimitivesService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let admitted = service.admit_mount().unwrap();
    let retirement = activation.deactivate();
    tokio::pin!(retirement);
    tokio::select! { result=&mut retirement=>panic!("accepted mount was not drained: {result:?}"),()=tokio::time::sleep(Duration::from_millis(20))=>{} }
    assert!(!service.is_active());
    assert!(service.admit_mount().is_none());
    drop(admitted);
    assert!(retirement.await.unwrap().cleanup_failures.is_empty());
    assert!(ctx.get::<CorePrimitivesService>().is_err());
}
