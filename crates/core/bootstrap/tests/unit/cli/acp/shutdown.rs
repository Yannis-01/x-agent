use super::finish_shutdown;
use std::{future, io, time::Duration};
use tokio::time::Instant;

#[tokio::test(start_paused = true)]
async fn stalled_private_host_stops_waiting_after_five_seconds() {
    let start = Instant::now();
    finish_shutdown(future::pending()).await.unwrap();
    assert_eq!(start.elapsed(), Duration::from_secs(5));
    let error = finish_shutdown(async { Err(io::Error::other("shutdown failed")) })
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "shutdown failed");
}
