use codeagent_plugin_sandbox_isolation::wasm_host::{
    HostError, WasiHostPlugin, WasiHostService, WasmLimits,
};
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{PreparedPlugin, Runtime};

#[tokio::test]
async fn detached_wasm_module_cannot_execute_after_host_generation_retires() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let handle = ctx
        .spawn(PreparedPlugin::prepare(WasiHostPlugin, WasmLimits::default()).unwrap())
        .await
        .unwrap();
    let service = ctx
        .reflect()
        .get::<WasiHostService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let host = service.new_host().unwrap();
    let artifact =
        wat::parse_str(r#"(module (func (export "echo") (param i64) (result i64) local.get 0))"#)
            .unwrap();
    let module = host.load(&artifact).unwrap();

    assert_eq!(module.invoke_i64("echo", 3).unwrap(), 3);
    handle.dispose().await.unwrap();
    assert!(ctx.get::<WasiHostService>().is_err());
    assert!(matches!(service.new_host(), Err(HostError::Cancelled)));
    assert!(matches!(
        module.invoke_i64("echo", 3),
        Err(HostError::Cancelled)
    ));
}
