use super::*;

/// UT: Explicit endpoints cannot redirect credentials away from loopback.
#[test]
fn ut_explicit_endpoint_accepts_only_a_concrete_loopback_origin() {
    assert_eq!(
        explicit_endpoint("http://127.0.0.1:8765").unwrap(),
        "127.0.0.1:8765".parse().unwrap()
    );
    assert!(explicit_endpoint("http://[::1]:8765/").is_ok());
    for address in [
        "https://127.0.0.1:8765",
        "http://192.0.2.1:8765",
        "http://127.0.0.1:0",
        "http://127.0.0.1:8765/session",
        "http://127.0.0.1:8765/?token=x",
        "http://user@127.0.0.1:8765",
        "http://localhost:8765",
    ] {
        assert!(explicit_endpoint(address).is_err(), "{address}");
    }
}

#[tokio::test]
async fn ut_shared_deadline_covers_body_and_errors_retain_both_ids() {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0; 512];
        assert!(stream.read(&mut request).await.unwrap() > 0);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 30\r\n\r\n{")
            .await
            .unwrap();
        std::future::pending::<()>().await;
    });
    let request = Request::get(format!("http://{address}/"))
        .body(Full::new(Bytes::new()))
        .unwrap();
    let client = Client::builder(TokioExecutor::new()).build_http();
    let error = exchange(&client, request, Duration::from_millis(500))
        .await
        .unwrap_err();
    server.abort();
    let error = with_receipt(
        error,
        &HeadlessAccepted {
            session_id: "session-a".into(),
            submission_id: "submission-b".into(),
        },
    );
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(
        error
            .to_string()
            .contains("session-a submission submission-b")
    );
}
