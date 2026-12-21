use agent_observation::TraceParent;

#[test]
fn traceparent_round_trip_preserves_flags_and_rejects_invalid_ids() {
    let root = TraceParent::root();
    assert_eq!(TraceParent::parse(&root.to_string()).unwrap(), root);
    let input = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-00";
    assert_eq!(TraceParent::parse(input).unwrap().to_string(), input);
    assert!(TraceParent::parse(&input.replace("00f067aa0ba902b7", "0000000000000000")).is_none());
    assert!(TraceParent::parse(&input.to_uppercase()).is_none());
    assert!(TraceParent::parse(&format!("{input}-00")).is_none());
}

#[test]
fn accepts_future_versions_and_preserves_only_valid_ordered_state() {
    let parent = "03-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-03-more";
    let context =
        TraceParent::parse_with_tracestate(parent, Some(" vendor=cookie state , , 12@tenant=42 "))
            .unwrap();
    assert_eq!(
        context.tracestate(),
        Some("vendor=cookie state,12@tenant=42")
    );
    assert!(context.sampled());
    assert_eq!(
        context.to_string(),
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-03"
    );
    for bad in [
        "vendor=valid,vendor=duplicate",
        "vendor=",
        "vendor=bad=value",
        "Vendor=invalid",
        "vendor=invalid\u{0000}value",
        "1vendor=invalid",
        "1@2=invalid",
    ] {
        let parsed = TraceParent::parse_with_tracestate(parent, Some(bad)).unwrap();
        assert_eq!(parsed.tracestate(), None, "{bad}");
    }
    let many = (0..33)
        .map(|i| format!("key{i}=v"))
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(
        TraceParent::parse_with_tracestate(parent, Some(&many))
            .unwrap()
            .tracestate(),
        None
    );
    assert!(TraceParent::parse(&parent.replace("03-more", "03more")).is_none());
}
