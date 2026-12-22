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
    let wire = crate::observation::ObserveWire::default();
    let failure = wire
        .scope(body.next::<()>(&test_context(), |_, _| {
            Ok(SseEvent {
                value: None,
                has_content: false,
            })
        }))
        .await
        .unwrap_err();
    assert_eq!(wire.snapshot().diagnostics.failure_stage, None);
    assert_eq!(failure.public_code(), "timeout");
}

#[tokio::test(start_paused = true)]
async fn equal_deadlines_use_the_total_timeout_not_a_retryable_idle_timeout() {
    for headers in [true, false] {
        let mut context = test_context();
        let start = TokioInstant::now();
        let limit = Duration::from_millis(500);
        context.deadline = (start + limit).into_std();
        let failure =
            wait_for_data::<&str>(&context, start, limit, headers, std::future::pending())
                .await
                .unwrap_err();
        assert_eq!(failure.category, ErrorCategory::Timeout);
        assert_eq!(failure.diagnostics().and_then(|d| d.cause), None);
        assert_eq!(start.elapsed(), limit);
    }
}

#[tokio::test(start_paused = true)]
async fn nonempty_bytes_reset_the_idle_deadline_but_empty_frames_do_not() {
    use futures_util::StreamExt;
    use http_body_util::StreamBody;
    use hyper::body::Frame;
    use std::convert::Infallible;

    let mut context = test_context();
    context.deadline = Instant::now() + Duration::from_secs(1200);
    let frames = stream::iter([
        (300, b": heartbeat\n\n".as_slice()),
        (300, b"data: partial".as_slice()),
        (300, b"".as_slice()),
    ])
    .then(|(delay, bytes)| async move {
        tokio::time::sleep(Duration::from_secs(delay)).await;
        Ok::<_, Infallible>(Frame::data(Bytes::from_static(bytes)))
    });
    let body = StreamBody::new(Box::pin(frames.chain(stream::pending())));
    let timeout = Duration::from_secs(480);
    let start = TokioInstant::now();
    let mut stream = body_frames(
        body,
        context,
        SseTimers::from_durations(timeout, timeout),
        |_| false,
    );
    let failure = stream.next().await.unwrap().err().unwrap();
    assert_eq!(
        failure.diagnostics().unwrap().cause,
        Some(core_contracts::ModelFailureCause::StreamIdleTimeout)
    );
    assert_eq!(start.elapsed(), Duration::from_secs(600) + timeout);
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn body_errors_preserve_classification_without_recording_error_text() {
    use crate::observation::{ObserveWire, record_response};
    use futures_util::StreamExt;
    use http_body_util::StreamBody;
    use hyper::body::Frame;
    use std::io::{Error, ErrorKind};

    for (cause, expected) in [
        (
            Error::new(ErrorKind::ConnectionReset, "private"),
            "connection_reset",
        ),
        (
            Error::new(ErrorKind::UnexpectedEof, "private"),
            "unexpected_eof",
        ),
        (
            Error::new(
                ErrorKind::UnexpectedEof,
                "peer closed connection without sending TLS close_notify: private",
            ),
            "tls_missing_close_notify",
        ),
        (Error::other("private"), "other"),
    ] {
        let wire = ObserveWire::default();
        wire.scope(async {
            record_response(200, true);
            let body = StreamBody::new(stream::iter([
                Ok(Frame::data(Bytes::from_static(
                    b"data: one\n\ndata: two\n\n",
                ))),
                Err(Error::other(cause)),
            ]));
            let mut frames = body_frames(body, test_context(), SseTimers::start(), |_| true);
            assert!(frames.next().await.unwrap().is_ok());
            assert!(frames.next().await.unwrap().is_ok());
            let error = frames.next().await.unwrap().err().unwrap();
            let code = if expected == "other" {
                "response_body_read_failed"
            } else {
                expected
            };
            assert_eq!(error.public_code(), code);
            assert_eq!(
                error.diagnostics().unwrap().stage,
                Some(core_contracts::ModelFailureStage::ResponseBody)
            );
            let public = serde_json::to_value(error.to_public_error()).unwrap();
            assert!(public.get("cause").is_none());
            assert!(!public.to_string().contains("private"));
            assert!(frames.next().await.is_none());
        })
        .await;
        let snapshot = wire.snapshot();
        let diagnostics = snapshot.diagnostics;
        assert_eq!(diagnostics.failure_stage, Some("response_body"));
        assert_eq!(diagnostics.io_error_kind, Some(expected));
        assert_eq!(diagnostics.sse_frames, Some(2));
        assert_eq!(diagnostics.http_status, Some(200));
        assert_eq!(diagnostics.terminal_received, Some(false));
        assert!(diagnostics.last_frame >= snapshot.first_token);
        assert!(!format!("{diagnostics:?}").contains("private"));
    }
}

#[tokio::test]
async fn retries_and_interleaved_calls_do_not_share_failure_evidence() {
    use crate::observation::*;
    let a = ObserveWire::default();
    let b = ObserveWire::default();
    tokio::join!(
        a.scope(async {
            record_response(200, true);
            tokio::task::yield_now().await;
            Truncation::MissingTerminal.failure();
            Truncation::InternalStream.failure();
        }),
        b.scope(async {
            record_send_error(&std::io::Error::from(std::io::ErrorKind::ConnectionRefused));
            tokio::task::yield_now().await;
        })
    );
    assert_eq!(
        a.snapshot().diagnostics.failure_stage,
        Some("missing_sse_terminal")
    );
    assert_eq!(
        b.snapshot().diagnostics.io_error_kind,
        Some("connection_refused")
    );
    assert_eq!(b.snapshot().diagnostics.http_status, None);
    a.scope(async { reset_attempt_diagnostics() }).await;
    assert_eq!(a.snapshot().diagnostics, AttemptDiagnostics::default());
    assert_eq!(b.snapshot().diagnostics.failure_stage, Some("send"));
}

#[tokio::test(start_paused = true)]
async fn active_stream_crosses_thirty_minutes_but_still_obeys_the_attempt_deadline() {
    use futures_util::StreamExt;
    use http_body_util::StreamBody;
    use hyper::body::Frame;
    use std::convert::Infallible;

    let mut context = test_context();
    context.deadline = Instant::now() + Duration::from_secs(2200);
    let frames = stream::iter([210; 11]).then(|delay| async move {
        tokio::time::sleep(Duration::from_secs(delay)).await;
        Ok::<_, Infallible>(Frame::data(Bytes::from_static(b"data: text\n\n")))
    });
    let started = TokioInstant::now();
    let mut body = SseBody::new(StreamBody::new(Box::pin(frames)), SseTimers::start());
    for _ in 0..10 {
        let event = body
            .next(&context, |_, _| {
                Ok(SseEvent {
                    value: Some(()),
                    has_content: true,
                })
            })
            .await
            .unwrap();
        assert_eq!(event, Some(()));
    }
    assert!(started.elapsed() >= Duration::from_secs(2100));
    let error = body
        .next(&context, |_, _| {
            Ok(SseEvent {
                value: Some(()),
                has_content: true,
            })
        })
        .await
        .unwrap_err();
    assert_eq!(error.public_code(), "timeout");
    assert!(started.elapsed() < Duration::from_secs(2202));
}
