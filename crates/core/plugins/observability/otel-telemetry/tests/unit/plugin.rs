use super::*;

#[tokio::test(start_paused = true)]
async fn drain_timeout_still_reports_pending_quality_counters() {
    let stats = Arc::new(Diagnostics::default());
    stats.input_overflow.inc();
    stats.dropped_children.add(288);
    stats.failed_batches.inc();
    let report = ReportOnDrop(stats.clone());
    let (finished, done) = oneshot::channel::<()>();
    let task = Worker(tokio::spawn(async move {
        let _finished = finished;
        let _report = report;
        std::future::pending::<()>().await;
    }));

    let start = time::Instant::now();
    task.drain().await;
    assert_eq!(start.elapsed(), Duration::from_secs(3));
    // Abort schedules cancellation. Wait for the task to release the sender.
    assert!(
        time::timeout(Duration::from_secs(1), done)
            .await
            .unwrap()
            .is_err()
    );
    assert_eq!(stats.input_overflow.get(), 0);
    assert_eq!(stats.dropped_children.get(), 0);
    assert_eq!(stats.failed_batches.get(), 0);
}
