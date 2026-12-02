use super::*;
use axum::{Json, Router, routing::get};
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::{
    net::TcpListener,
    sync::Notify,
    time::{advance, pause, resume, sleep, timeout},
};

#[tokio::test]
async fn periodic_check_enters_required_update_and_pauses_version_polling() {
    let checks = Arc::new(AtomicUsize::new(0));
    let request_count = checks.clone();
    let router = Router::new()
        .route(
            "/api/v1/capabilities",
            get(|| async {
                Json(json!({
                    "protocol_version":"codeagent.v1",
                    "transports":["sse"],
                    "features":["product_updates"]
                }))
            }),
        )
        .route(
            "/api/v2/update/check",
            get(move || {
                request_count.fetch_add(1, Ordering::SeqCst);
                async { Json(json!({"silentUpdateFailed":true})) }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = Client::connect(address, Some("fixture")).await.unwrap();
    let entered = Arc::new(Notify::new());
    let ready = Arc::new(Notify::new());
    let mut screen = Screen::new(
        "fixture".into(),
        DialogWriter {
            buffer: Vec::new(),
            entered: entered.clone(),
            ready: ready.clone(),
        },
    );
    let (send_line, mut input) = mpsc::channel(1);
    let (_session_events, mut events) = mpsc::channel(1);

    let terminal = tokio::spawn(async move {
        interact(
            client,
            &mut screen,
            &mut input,
            &mut events,
            Updates::default(),
        )
        .await
        .unwrap()
    });
    // The prompt proves that the event loop has armed its real polling timer.
    send_line.send(Ok("/help".into())).await.unwrap();
    let deadline = std::time::Duration::from_secs(5);
    timeout(deadline, entered.notified()).await.unwrap();
    assert_eq!(checks.load(Ordering::SeqCst), 0);
    pause();
    advance(POLL_INTERVAL).await;
    resume();
    timeout(deadline, ready.notified()).await.unwrap();
    assert_eq!(checks.load(Ordering::SeqCst), 1);
    pause();
    advance(POLL_INTERVAL * 2).await;
    resume();
    sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(checks.load(Ordering::SeqCst), 1);

    send_line.send(Ok("2".into())).await.unwrap();
    assert_eq!(terminal.await.unwrap(), ExitCode::FAILURE);
    server.abort();
}

struct DialogWriter {
    buffer: Vec<u8>,
    entered: Arc<Notify>,
    ready: Arc<Notify>,
}

impl Write for DialogWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.buffer.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        let contains = |marker: &str| {
            self.buffer
                .windows(marker.len())
                .any(|bytes| bytes == marker.as_bytes())
        };
        if contains("以 // 开头") {
            self.entered.notify_one();
        }
        if contains("请选择") {
            self.ready.notify_one();
        }
        Ok(())
    }
}
