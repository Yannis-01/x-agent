//! 使用单调时钟验证窗口边界、熔断和逐步恢复。

use super::*;

fn worker_health(policy: WorkerHealthPolicy) -> WorkerHealth {
    WorkerHealth::new(policy, Duration::from_secs(10)).unwrap()
}

fn complete(health: &mut WorkerHealth, start: Instant, duration: Duration, failed: bool) {
    health.deadline(start, 60_000).unwrap();
    let admission = health.admit(start);
    health.record(admission, start + duration, failed);
}

#[test]
fn exact_error_threshold_does_not_trip_and_samples_expire() {
    let mut health = worker_health(WorkerHealthPolicy::default());
    let start = Instant::now();
    for _ in 0..19 {
        complete(&mut health, start, Duration::ZERO, false);
    }
    complete(&mut health, start, Duration::ZERO, true);
    assert_eq!(
        health.report(start, HealthStatus::Healthy),
        (HealthStatus::Healthy, 0.05, 0.0)
    );
    let end = start + Duration::from_secs(300);
    assert_eq!(
        health.report(end, HealthStatus::Healthy),
        (HealthStatus::Healthy, 0.0, 0.0)
    );
    complete(&mut health, end, Duration::ZERO, true);
    assert_eq!(
        health.report(end, HealthStatus::Healthy),
        (HealthStatus::Unhealthy, 1.0, 0.0)
    );
}

#[test]
fn nearest_rank_p95_uses_strict_baseline_limit() {
    let mut health = worker_health(WorkerHealthPolicy {
        p95_baseline: Some(Duration::from_millis(10)),
        ..WorkerHealthPolicy::default()
    });
    let start = Instant::now();
    let baseline_limit = Duration::from_millis(20);
    let above_limit = Duration::from_millis(21);
    for index in 0..19 {
        complete(
            &mut health,
            start + baseline_limit * index,
            baseline_limit,
            false,
        );
    }
    let last = start + baseline_limit * 19;
    complete(&mut health, last, above_limit, false);
    let end = last + above_limit;
    assert_eq!(
        health.report(end, HealthStatus::Healthy),
        (HealthStatus::Healthy, 0.0, 20.0)
    );
    complete(&mut health, end, above_limit, false);
    assert_eq!(
        health.report(end + above_limit, HealthStatus::Healthy),
        (HealthStatus::Unhealthy, 0.0, 21.0)
    );
}

#[test]
fn failed_probe_restarts_cooldown_and_recovery_restricts_concurrency() {
    let mut health = worker_health(WorkerHealthPolicy::default());
    let start = Instant::now();
    let in_flight = health.admit(start);
    complete(&mut health, start, Duration::ZERO, true);
    let ready = start + Duration::from_secs(60);
    assert!(
        health
            .deadline(ready - Duration::from_millis(1), 60_000)
            .is_err()
    );
    assert_eq!(health.deadline(ready, 60_000).unwrap(), 10_000);
    let probe = health.admit(ready);
    health.record(in_flight, ready, true);
    assert!(health.deadline(ready, 60_000).is_err());
    health.record(probe, ready, true);
    assert!(health.deadline(ready, 60_000).is_err());

    let ready = ready + Duration::from_secs(60);
    complete(&mut health, ready, Duration::ZERO, false);
    assert_eq!(
        health.report(ready, HealthStatus::Healthy).0,
        HealthStatus::Degraded
    );
    let cancelled = health.admit(ready);
    assert!(health.deadline(ready, 60_000).is_err());
    health.cancel(cancelled);
    complete(&mut health, ready, Duration::ZERO, false);
    complete(&mut health, ready, Duration::ZERO, false);
    assert_eq!(health.deadline(ready, 60_000).unwrap(), 60_000);
    assert_eq!(
        health.report(ready, HealthStatus::Healthy).0,
        HealthStatus::Healthy
    );

    // 保留历史指标，恢复后的正常流量使用新的判定窗口。
    complete(&mut health, ready, Duration::ZERO, false);
    let (status, error_rate, _) = health.report(ready, HealthStatus::Healthy);
    assert_eq!(status, HealthStatus::Healthy);
    assert_eq!(error_rate, 3.0 / 7.0);
}

#[test]
fn old_completions_do_not_trip_a_recovered_circuit() {
    let mut health = worker_health(WorkerHealthPolicy::default());
    let start = Instant::now();
    let old = health.admit(start);
    complete(&mut health, start, Duration::ZERO, true);
    let ready = start + Duration::from_secs(60);
    for _ in 0..3 {
        complete(&mut health, ready, Duration::ZERO, false);
    }
    health.record(old, ready, true);
    let (status, error_rate, p95) = health.report(ready, HealthStatus::Healthy);
    assert_eq!(status, HealthStatus::Healthy);
    assert_eq!(error_rate, 0.4);
    assert!((60_000.0..65_000.0).contains(&p95));
    assert_eq!(health.deadline(ready, 60_000).unwrap(), 60_000);
}
