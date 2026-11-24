use super::*;

#[test]
fn streamed_text_binding_preserves_the_exact_package_and_requires_opt_in() {
    let digest = "7a".repeat(32);
    let value = format!("uppercase=example.worker@1.0.0#{digest}");
    let unary = WorkerBinding::parse_text_tool(&value).unwrap();
    let streaming = WorkerBinding::parse_stream_text_tool(&value).unwrap();
    assert_eq!(unary.digest, streaming.digest);
    assert_eq!(unary.operation(), streaming.operation());
    assert!(!unary.streaming);
    assert!(streaming.streaming);
    assert!(
        WorkerBinding::parse_stream_text_tool(&value.replace("uppercase", "save_artifact"))
            .is_err()
    );
}

#[test]
fn only_stateless_business_bindings_use_read_only_worker_policy() {
    let pin = format!("example.worker@1.0.0#{}", "7a".repeat(32));
    let text = format!("uppercase={pin}");
    let policy = Weak::new();
    for binding in [
        WorkerBinding::parse_text_tool(&text).unwrap(),
        WorkerBinding::parse_stream_text_tool(&text).unwrap(),
        WorkerBinding::parse_provider(&pin).unwrap(),
        WorkerBinding::parse_memory(&pin).unwrap(),
    ] {
        assert!(matches!(
            binding.route_policy(&policy),
            WorkerRoutePolicy::ReadOnly(_)
        ));
    }
    for binding in [
        WorkerBinding::parse(&pin).unwrap(),
        WorkerBinding::parse_stateful_control(&pin).unwrap(),
        WorkerBinding::parse_stateful_text_tool(&text).unwrap(),
        WorkerBinding::parse_executor(&pin).unwrap(),
    ] {
        assert!(matches!(
            binding.route_policy(&policy),
            WorkerRoutePolicy::IdentityOnly
        ));
    }
}
