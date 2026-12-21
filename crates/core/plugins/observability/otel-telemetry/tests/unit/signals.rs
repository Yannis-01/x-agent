use super::*;

fn finished(ms: u64, end: u64) -> Span {
    Span {
        trace_id: vec![1; 16],
        span_id: vec![2; 8],
        name: "agent.run".into(),
        attributes: vec![
            text("codeagent.outcome", "completed"),
            text("session.id", "private-id"),
            text("gen_ai.conversation.id", "private-id"),
            text("gen_ai.input.messages", "not-for-logs"),
            text("gen_ai.output.messages", "not-for-logs"),
            text("gen_ai.tool.call.arguments", "not-for-logs"),
            text("gen_ai.tool.call.result", "not-for-logs"),
            text("future.untrusted", "not-for-logs"),
        ],
        start_time_unix_nano: end - ms * 1_000_000,
        end_time_unix_nano: end,
        ..Default::default()
    }
}

#[test]
fn duration_has_bounded_dimensions_and_the_slowest_exemplar() {
    let id = identity();
    let end = 1_000_000_000;
    let mut slow = finished(600, end);
    slow.span_id = vec![3; 8];
    let encoded = encode_metrics(&id, metrics(&[finished(10, end), slow], 1, end));
    let req = ExportMetricsServiceRequest::decode(encoded.as_slice()).unwrap();
    let metrics = &req.resource_metrics[0].scope_metrics[0].metrics;
    assert_eq!(metrics.len(), 1);
    let Some(metric::Data::Histogram(h)) = &metrics[0].data else {
        panic!()
    };
    assert_eq!(h.data_points.len(), 1);
    let p = &h.data_points[0];
    assert_eq!(p.count, 2);
    assert_eq!(p.bucket_counts[0], 1);
    assert_eq!(p.bucket_counts.iter().sum::<u64>(), 2);
    assert_eq!(p.exemplars[0].span_id, vec![3; 8]);
    assert_eq!(p.attributes.len(), 2);
    assert!(!encoded.windows(10).any(|w| w == b"private-id"));
}

#[test]
fn summary_and_failure_link_to_existing_spans_without_copying_arbitrary_attributes() {
    let mut span = finished(1, 2_000_000);
    let rec = diagnostic(&span, 3_000_000).unwrap();
    assert_eq!(rec.trace_id, span.trace_id);
    assert_eq!(rec.span_id, span.span_id);
    assert!(
        rec.attributes
            .contains(&text("gen_ai.conversation.id", "private-id"))
    );
    let body = encode_logs(&identity(), vec![rec]);
    assert!(!body.windows(12).any(|w| w == b"not-for-logs"));
    span.name = "tool.call".into();
    assert!(diagnostic(&span, 3_000_000).is_none());
    span.attributes[0] = text("codeagent.outcome", "failed");
    assert_eq!(diagnostic(&span, 3_000_000).unwrap().severity_number, 17);
}
