//! 已签名的文本组件不得从新 Policy 代借用授权。

use super::*;
use crate::service::builtin_runtime::BuiltinRuntime;
use crate::tests::wasi_component::signed_configured_wasi_fixture;
use crate::{
    InstalledPluginInventory, install_local_plugin,
    service::critical_policy::{PolicyPlugin, PolicyService},
};
use codeagent_plugin_authorization_and_approval::gateway::CapabilityGateway;
use codeagent_plugin_extension_management::{
    HostCompatibility, PluginManagerPlugin, PluginManagerService, PluginPackagePin,
    RuntimeHealthPolicy, TrustedKeyRing,
};
use codeagent_plugin_sandbox_isolation::wasm_host::WasmLimits;
use cordis_rs::Service;
use core_contracts::PluginId;
use ed25519_dalek::SigningKey;
use std::sync::Mutex;

const TEXT: &str = "fixture.policy-text";

#[tokio::test]
async fn retired_policy_generation_blocks_signed_wasi_calls_and_probes() {
    let data = tempfile::tempdir().unwrap();
    let mut trust = TrustedKeyRing::default();
    trust
        .insert(
            "fixture",
            SigningKey::from_bytes(&[0x23; 32])
                .verifying_key()
                .to_bytes(),
        )
        .unwrap();
    for (id, role, capability, reply) in [(TEXT, "tool", "uppercase", "wasi result")] {
        let path = data.path().join(format!("{id}.zip"));
        std::fs::write(
            &path,
            signed_configured_wasi_fixture(
                id,
                "1.0.0",
                role,
                &[capability],
                reply,
                "fixed",
                ("", &[], ""),
            ),
        )
        .unwrap();
        install_local_plugin(data.path(), &path, &trust).unwrap();
    }
    let inventory = InstalledPluginInventory::open(data.path(), trust).unwrap();
    let host = WasmHost::new(WasmLimits::default()).unwrap();
    host.configure_wasi_health(RuntimeHealthPolicy::default(), Instant::now())
        .unwrap();

    let mut runtime = BuiltinRuntime::new();
    let manager = runtime
        .mount_service::<_, PluginManagerService>(PluginManagerPlugin, HostCompatibility::default())
        .await
        .unwrap();
    let policy_id = PluginId::from(PolicyService::NAME);
    let shared_policy = Arc::new(Mutex::new(CapabilityGateway::default()));
    runtime
        .mount(
            policy_id.clone(),
            PolicyPlugin::default(),
            shared_policy.clone(),
        )
        .await
        .unwrap();
    let old_policy = runtime.service::<PolicyService>().unwrap();
    let policy = Arc::downgrade(&old_policy);

    let (text_package, text_fence) = verified_package(&inventory, TEXT, manager.clone());
    let catalog = WasiTextCatalog::from_package(
        &host,
        &[TextOperation::Uppercase],
        &text_package,
        &text_fence,
        &policy,
    )
    .unwrap();
    let tool = catalog.tool_for(TextOperation::Uppercase).unwrap();
    let call = TextToolCall {
        call_id: "test-call".into(),
        operation: TextOperation::Uppercase,
        text: "wasi".into(),
    };
    assert!(matches!(
        tool.invoke(&call, None, caller()).await,
        Ok(TextToolOutcome::Completed(output)) if output == "wasi result"
    ));
    let mut wrong_version = caller();
    wrong_version.plugin_version = Some("2.0.0".into());
    assert!(matches!(
        tool.invoke(&call, None, wrong_version.clone()).await,
        Err(ErrorCategory::PermissionDenied)
    ));

    assert!(runtime.unmount(&policy_id).await.unwrap());
    runtime
        .mount(policy_id, PolicyPlugin::default(), shared_policy)
        .await
        .unwrap();
    assert!(!old_policy.is_active());
    assert!(runtime.service::<PolicyService>().unwrap().is_active());
    // 即使旧代仍被其他调用持有，重新挂载也不会让旧路由获得新一代授权。
    assert!(matches!(
        tool.invoke(&call, None, caller()).await,
        Err(ErrorCategory::Unavailable)
    ));
    assert_eq!(
        tool.probe(&call, caller()).await,
        WasiProbeOutcome::Deferred
    );
    assert_eq!(
        catalog
            .package_health()
            .unwrap()
            .report(Instant::now())
            .unwrap()
            .samples,
        1
    );
    runtime.shutdown().await.unwrap();
}

fn verified_package(
    inventory: &InstalledPluginInventory,
    id: &str,
    manager: Arc<PluginManagerService>,
) -> (VerifiedPluginPackage, WasiDispatchFence) {
    let package = inventory.load_verified(id, "1.0.0").unwrap();
    let fence = inventory.wasi_dispatch_fence(id, PluginPackagePin::from(&package), manager);
    (package, fence)
}

fn caller() -> CallContext {
    let mut context = CallContext::new(
        "wasi-request".into(),
        "wasi-trace".into(),
        Instant::now() + Duration::from_secs(5),
        "local-user".into(),
    );
    context.session_id = Some("test-session".into());
    context.turn_id = Some("test-turn".into());
    context.workspace_id = Some("test-workspace".into());
    context
}
