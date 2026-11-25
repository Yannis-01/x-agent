use super::*;

#[test]
fn pins_exact_memory_package_and_preserves_legacy_tool_identity() {
    let tool = Some([0x11; 32]);
    let memory = Some([0x33; 32]);
    assert_eq!(combined_fingerprint(None, None), None);
    assert_eq!(combined_fingerprint(tool, None), tool);
    assert_ne!(combined_fingerprint(None, memory), memory);
    let mixed = combined_fingerprint(tool, memory);
    assert_ne!(mixed, combined_fingerprint(tool, Some([0x55; 32])));
    assert_ne!(mixed, combined_fingerprint(None, memory));
    assert_ne!(mixed, combined_fingerprint(memory, tool));
}

#[tokio::test]
async fn loopback_service_returns_mounted_provider_with_pinned_tool_identity() {
    use agent_kernel::KernelModelProvider;

    let mut runtime = super::super::BuiltinRuntime::new();
    let provider = LoopbackModelProvider::new("127.0.0.1:9000".parse().unwrap(), "fixture", None)
        .unwrap()
        .with_tool_fingerprint([0x17; 32]);
    let expected = provider.text_provider_identity().unwrap().config_digest;

    let bound = runtime
        .mount_service::<_, LoopbackModelService>(LoopbackModelPlugin, provider)
        .await
        .unwrap();

    let service = runtime.service::<LoopbackModelService>().unwrap();
    assert_eq!(
        bound.text_provider_identity().unwrap().config_digest,
        expected
    );
    assert!(Arc::ptr_eq(&bound, &service));
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn static_model_admission_does_not_pin_a_retired_provider() {
    use super::super::{BuiltinRuntime, serving::bind_static_provider_admission};
    use crate::ServerState;
    use agent_plugins_model::{ModelProviderPlugin, ModelProviderService};
    use cordis_kernel::Service;

    let mut runtime = BuiltinRuntime::new();
    let provider = LoopbackModelProvider::new("127.0.0.1:9000".parse().unwrap(), "fixture", None)
        .unwrap()
        .with_tool_fingerprint([0x17; 32]);
    let loopback = runtime
        .mount_service::<_, LoopbackModelService>(LoopbackModelPlugin, provider.clone())
        .await
        .unwrap();
    let generic = runtime
        .mount_service::<_, ModelProviderService<LoopbackModelProvider>>(
            ModelProviderPlugin::new(),
            provider,
        )
        .await
        .unwrap();
    let mut state = ServerState::with_auth_token("local");
    bind_static_provider_admission(
        &mut state,
        loopback.as_ref(),
        LoopbackModelService::is_active,
    );
    let select_loopback = state.admission_provider.take().unwrap();
    bind_static_provider_admission(
        &mut state,
        generic.as_ref(),
        ModelProviderService::<LoopbackModelProvider>::is_active,
    );
    let select_generic = state.admission_provider.take().unwrap();
    assert!(select_loopback().is_some());
    assert!(select_generic().is_some());
    runtime
        .unmount(&LoopbackModelService::NAME.into())
        .await
        .unwrap();
    runtime
        .unmount(&ModelProviderService::<LoopbackModelProvider>::NAME.into())
        .await
        .unwrap();
    assert!(select_loopback().is_none());
    assert!(select_generic().is_none());
}
