use super::*;
use futures_util::stream;

fn test_context() -> CallContext {
    CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(5),
        "owner".into(),
    )
}

#[tokio::test]
async fn waiting_for_sse_bytes_is_bounded_by_the_read_idle_deadline() {
    use http_body_util::StreamBody;
    use hyper::body::Frame;
    use std::convert::Infallible;

    let mut body = SseBody::new(
        StreamBody::new(stream::pending::<Result<Frame<Bytes>, Infallible>>()),
        SseTimers::from_durations(Duration::from_secs(10), Duration::from_secs(1)),
    );
    body.last_frame = TokioInstant::now() - Duration::from_secs(2);
    let failure = body
        .next::<()>(&test_context(), |_, _| {
            Ok(SseEvent {
                value: None,
                has_content: false,
            })
        })
        .await
        .unwrap_err();
    assert_eq!(failure.public_code(), "timeout");
}
