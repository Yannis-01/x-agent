use super::*;
use crate::{Config, config::Source};

fn trace_destination(config: Config) -> Destination {
    let Source::Explicit(target) = config.source else {
        panic!()
    };
    Routes::build(vec![*target]).traces.unwrap()
}
use crate::wire::Span;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTracePartialSuccess;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

// Explicit opt-in even under --include-ignored. Never copy real execution data into the probe.
#[tokio::test]
#[ignore = "sends one synthetic trace to the operator-selected endpoint"]
async fn otlp_probe() {
    if std::env::var("CODEAGENT_OTEL_PROBE").as_deref() != Ok("send") {
        eprintln!("No probe sent. Set CODEAGENT_OTEL_PROBE=send for this test.");
        return;
    }
    // This standalone probe runs outside the Core host and its environment service.
    let config = Config::from_lookup(|key| {
        std::env::var_os(key).map(|value| value.into_string().unwrap_or_default())
    })
    .expect("invalid configuration")
    .expect("plugin disabled");
    let destination = trace_destination(config);
    let session = format!("codeagent-probe-{:016x}", rand::random::<u64>());
    let run = crate::trace::Run {
        session: session.clone(),
        id: "synthetic".into(),
    };
    let span = crate::wire::OpenSpan::start(
        None,
        &run,
        crate::trace::Kind::Agent,
        std::time::SystemTime::now(),
    )
    .finish(
        crate::trace::Outcome::Completed,
        std::time::SystemTime::now(),
    );
    upload(&destination, encode(vec![span]))
        .await
        .expect("OTLP export failed");
    eprintln!("OTLP request accepted. Look for session.id={session}");
}

#[test]
fn throttle_accepts_seconds_and_http_dates() {
    let now = std::time::UNIX_EPOCH;
    let expected = Some(Duration::from_secs(5));
    assert_eq!(retry_after("5", now), expected);
    assert_eq!(retry_after("Thu, 01 Jan 1970 00:00:05 GMT", now), expected);
    assert_eq!(retry_after("invalid", now), None);
}

async fn receiver() -> (TcpListener, Config) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let config = Config::from_lookup(|key| match key {
        "CODEAGENT_OTEL_ENABLED" => Some("1".into()),
        "CODEAGENT_OTEL_TRACES_ENDPOINT" => Some(format!("{url}/v1/traces")),
        "CODEAGENT_OTEL_HEADERS" => {
            Some(r#"{"Authorization":"Bearer secret","x-tenant-id":"tenant"}"#.into())
        }
        _ => None,
    })
    .unwrap()
    .unwrap();
    (listener, config)
}

#[tokio::test]
async fn throttle_applies_to_the_next_batch_after_abandoning_one() {
    let (listener, config) = receiver().await;
    let destination = trace_destination(config);
    let (tx, rx) = crate::queue::channels(1, BATCH + 1);
    for _ in 0..=BATCH {
        tx.children.try_send(Span::default()).unwrap();
    }
    drop(tx);
    let serve = async {
        let mut throttled = None;
        for code in [429, 200] {
            let (mut stream, _) = listener.accept().await.unwrap();
            if let Some(start) = throttled {
                assert!(Instant::now().duration_since(start) >= Duration::from_secs(4));
            }
            let mut request = Vec::new();
            while !request.windows(4).any(|s| s == b"\r\n\r\n") {
                assert!(stream.read_buf(&mut request).await.unwrap() > 0);
            }
            let offset = request.windows(4).position(|s| s == b"\r\n\r\n").unwrap() + 4;
            let length: usize = std::str::from_utf8(&request[..offset])
                .unwrap()
                .lines()
                .find_map(|l| l.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            while request.len() < length + offset {
                assert!(stream.read_buf(&mut request).await.unwrap() > 0);
            }
            throttled = Some(Instant::now());
            let body = if code == 200 {
                r#"{"partialSuccess":{"rejectedSpans":"1"}}"#
            } else {
                ""
            };
            let ack = format!(
                "HTTP/1.1 {code} Response\r\nRetry-After: 4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(ack.as_bytes()).await.unwrap();
        }
    };
    let stats = Diagnostics::default();
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(serve, send(destination, rx, &stats));
    })
    .await
    .unwrap();
    assert_eq!(stats.failed_batches.get(), 1);
    assert_eq!(stats.partial_batches.get(), 1);
}

async fn exercise(responses: &[(u16, &str, &[u8])]) -> Result<(), Failure> {
    let (listener, config) = receiver().await;
    let destination = trace_destination(config);
    let serve = async {
        for (code, extra, body) in responses {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut actual = Vec::new();
            while !actual.ends_with(b"\r\n\r\ndata") {
                let n = stream.read_buf(&mut actual).await.unwrap();
                assert!(n > 0 && actual.len() < 4096);
            }
            let headers = String::from_utf8(actual).unwrap().to_ascii_lowercase();
            assert!(headers.contains("authorization: bearer secret\r\n"));
            assert!(headers.contains("x-tenant-id: tenant\r\n"));
            let response = format!(
                "HTTP/1.1 {code} Response\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            stream.write_all(body).await.unwrap();
        }
    };
    tokio::time::timeout(Duration::from_secs(4), async {
        let (_, result) = tokio::join!(serve, upload(&destination, b"data".to_vec()));
        result
    })
    .await
    .expect("unexpected number of requests")
}

#[tokio::test]
async fn retries_same_payload_and_limits_attempts() {
    let busy = (503, "Retry-After: 0\r\n", &b""[..]);
    exercise(&[busy, (429, "", b""), (200, "", b"")])
        .await
        .unwrap();
    let failure = exercise(&[busy; 3]).await.unwrap_err();
    assert_eq!(failure.status, 503);
    assert_eq!(
        exercise(&[(429, "Retry-After: 20\r\n", b"")])
            .await
            .unwrap_err()
            .status,
        429
    );
}

#[tokio::test]
async fn understands_gateway_receipts_and_does_not_replay_partial_batches() {
    let json = "Content-Type: application/json; charset=utf-8\r\n";
    let ok = br#"{"successes":[{"id":"one","status":201}],"errors":[]}"#;
    for status in [200, 207] {
        exercise(&[(status, json, ok)]).await.unwrap();
        let partial = br#"{"successes":[{"id":"one","status":201}],"errors":[{"status":400}]}"#;
        assert_eq!(
            exercise(&[(status, json, partial)])
                .await
                .unwrap_err()
                .reason,
            "partial_success"
        );
    }
    exercise(&[(200, json, b" {}\n")]).await.unwrap();
    exercise(&[(200, json, br#"{"name":"trace-batch","id":"42","data":{}}"#)])
        .await
        .unwrap();
    exercise(&[(200, json, br#"{"partialSuccess":{"rejectedSpans":0}}"#)])
        .await
        .unwrap();
    let partial = br#"{"partialSuccess":{"rejectedSpans":"1"}}"#;
    assert_eq!(
        exercise(&[(200, json, partial)]).await.unwrap_err().reason,
        "partial_success"
    );
    for invalid in [
        br#"{"errors":[]}"#.as_slice(),
        br#"{"error":"unauthorized"}"#,
        br#"{"name":"trace-batch","id":"42","data":{},"success":false}"#,
        b"<html>",
        b"{",
    ] {
        assert_eq!(
            exercise(&[(200, json, invalid)]).await.unwrap_err().reason,
            "invalid_ack"
        );
    }
}

#[tokio::test]
async fn permanent_errors_and_partial_success_do_not_retry() {
    assert_eq!(
        exercise(&[(307, "Location: /unexpected\r\n", b"")])
            .await
            .unwrap_err()
            .status,
        307
    );
    let partial = ExportTraceServiceResponse {
        partial_success: Some(ExportTracePartialSuccess {
            rejected_spans: 1,
            error_message: "private server message".into(),
        }),
    }
    .encode_to_vec();
    assert_eq!(
        exercise(&[(200, "", &partial)]).await.unwrap_err().reason,
        "partial_success"
    );
    assert_eq!(
        exercise(&[(200, "", b"not protobuf")])
            .await
            .unwrap_err()
            .reason,
        "invalid_ack"
    );
    for code in [401, 403, 500] {
        assert_eq!(exercise(&[(code, "", b"")]).await.unwrap_err().status, code);
    }
}
