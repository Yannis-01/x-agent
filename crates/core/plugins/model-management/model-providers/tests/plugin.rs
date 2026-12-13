//! 回环插件发布受代次保护的端口，在线快照保持这一约束。

use codeagent_plugin_model_providers::{
    LoopbackModelPlugin, LoopbackModelProvider, LoopbackModelService,
};
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use core_contracts::{CallContext, ErrorCategory};
use core_contracts::{
    KernelMessage, KernelModelProvider, KernelModelRequest, ModelChunk, TextOperation,
};
use futures_util::StreamExt;
use std::{
    io::ErrorKind,
    net::TcpListener,
    time::{Duration, Instant},
};
use tokio::runtime::Handle;

#[test]
fn only_manual_launch_requires_the_registered_environment_reader() {
    let address = "127.0.0.1:12345".parse().unwrap();
    // No environment plugin is installed in this test binary. A managed launch
    // uses its credential resolver, and manual launch must not bypass registration.
    let managed = LoopbackModelProvider::from_launcher(address, "fixture", true).unwrap();
    assert!(!managed.has_static_bearer());
    assert!(LoopbackModelProvider::from_launcher(address, "fixture", false).is_err());
}

#[tokio::test]
async fn online_provider_and_probe_snapshots_reject_network_access_after_retirement() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let provider =
        LoopbackModelProvider::new(listener.local_addr().unwrap(), "fixture", Some("token"))
            .unwrap();
    let expected = provider.credential_scope();
    let changed = provider
        .clone()
        .with_text_tools(vec![TextOperation::Uppercase])
        .with_dispatch_fingerprint(Some([0x71; 32]));
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let fiber = context
        .spawn(PreparedPlugin::prepare(LoopbackModelPlugin, provider).unwrap())
        .await
        .unwrap();
    let service = context.get::<LoopbackModelService>().unwrap();
    let snapshot = service
        .call(|service, _| service.clone())
        .unwrap()
        .with_text_tools(vec![TextOperation::Uppercase])
        .with_dispatch_fingerprint(Some([0x71; 32]));
    let probe = snapshot.probe_handle();
    assert_eq!(probe.credential_scope(), expected);
    let identity = snapshot.approval_provider_identity().unwrap();
    let expected_identity = changed.approval_provider_identity().unwrap();
    assert_eq!(identity.plugin_id, expected_identity.plugin_id);
    assert_eq!(identity.plugin_version, expected_identity.plugin_version);
    assert_eq!(identity.config_digest, expected_identity.config_digest);
    assert!(snapshot.pins_dispatch_configuration());
    assert!(snapshot.is_active());

    let messages = [KernelMessage::User("请求".into())];
    let request = || KernelModelRequest {
        messages: &messages,
        remaining_tokens: 20,
        remaining_cost_micros: 10,
    };
    let call = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(5),
        "owner".into(),
    );
    let mut stream = core_contracts::ModelAdapter::stream(&snapshot, request(), call.clone());
    fiber.dispose().await.unwrap();
    assert!(context.get::<LoopbackModelService>().is_err());
    assert!(!snapshot.is_active());
    let Some(ModelChunk::Finish(Err(failure))) = stream.next().await else {
        panic!("expected the pending stream to reject the retired provider");
    };
    assert_eq!(failure.category, ErrorCategory::Unavailable);
    assert!(stream.next().await.is_none());

    assert_eq!(
        snapshot.preflight(&request(), &call),
        Err(ErrorCategory::Unavailable)
    );
    assert_eq!(
        snapshot
            .complete(request(), call)
            .await
            .unwrap_err()
            .category,
        ErrorCategory::Unavailable
    );
    assert_eq!(
        probe.probe_health(None).await,
        Err(ErrorCategory::Unavailable)
    );
    assert_eq!(
        probe
            .probe_bearer(&http::HeaderValue::from_static("Bearer candidate"))
            .await,
        Err(ErrorCategory::Unavailable)
    );
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}
