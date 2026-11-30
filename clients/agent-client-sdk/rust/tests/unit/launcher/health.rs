use super::*;
use http::StatusCode;
use std::future::ready;

#[tokio::test(start_paused = true)]
async fn resets_on_a_4xx_and_reports_an_unreachable_live_process_at_the_deadline() {
    let server = ReadyServer {
        base_url: "http://127.0.0.1:9".into(),
        token: "fixture-token".into(),
        pid: 2,
        version: None,
    };
    let start = Instant::now();
    let mut probes = Vec::new();
    let entries = Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured = entries.clone();
    let logger: Logger = Arc::new(move |level, message| {
        captured.lock().unwrap().push((level, message.to_owned()));
    });
    let detail = probe_until_dead(&server, Some(&logger), || {
        probes.push(start.elapsed().as_secs());
        let status = if probes.len() == 2 {
            StatusCode::UNAUTHORIZED
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        };
        ready(Ok(status))
    })
    .await;
    assert_eq!(&probes[..4], &[30, 90, 120, 180]);
    assert_eq!(probes.last(), Some(&690));
    let entries = entries.lock().unwrap();
    assert!(
        entries
            .iter()
            .any(|(_, message)| message.contains("failures=1; error_type=http; probe_ms=0"))
    );
    assert!(
        entries
            .iter()
            .any(|(_, message)| message.contains("ACCELERATE -> NORMAL"))
    );
    assert!(detail.starts_with("reason=health; errorType=http; failures=3;"));
}
