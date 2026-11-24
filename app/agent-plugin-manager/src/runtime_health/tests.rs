use super::*;
use std::time::{Duration, Instant};

#[test]
fn changing_and_rolling_back_the_window_preserves_retained_samples_and_leases() {
    let original = RuntimeHealthPolicy::default();
    let mut health = RuntimeHealth::new(original).unwrap();
    let start = Instant::now();
    record(&mut health, start, Duration::ZERO, false);
    let now = start + Duration::from_secs(8);
    let running = health.admit(now).unwrap();
    let smaller = RuntimeHealthPolicy {
        window: Duration::from_secs(2),
        ..original
    };
    health.reconfigure(smaller, now).unwrap();
    assert_eq!(health.report(now).samples, 0);
    health.record(running, now, false);
    assert_eq!(health.report(now).samples, 1);
    health.reconfigure(original, now).unwrap();
    assert_eq!(health.report(now).samples, 2);
    assert_eq!(
        health.admission_kind(now),
        Some(HealthAdmissionKind::Regular)
    );
}

#[test]
fn hot_threshold_uses_existing_results_and_keeps_one_recovery_probe() {
    let original = RuntimeHealthPolicy {
        latency_baseline: LatencyBaseline::Fixed(Duration::from_millis(100)),
        p95_baseline_multiplier: 4,
        ..RuntimeHealthPolicy::default()
    };
    let mut health = RuntimeHealth::new(original).unwrap();
    let start = Instant::now();
    record(&mut health, start, Duration::from_millis(220), false);
    let now = start + Duration::from_millis(220);
    assert_eq!(health.report(now).state, RuntimeHealthState::Healthy);
    let stricter = RuntimeHealthPolicy {
        p95_baseline_multiplier: 2,
        ..original
    };
    health.reconfigure(stricter, now).unwrap();
    assert_eq!(health.report(now).state, RuntimeHealthState::Unhealthy);
    let later = now + Duration::from_secs(11);
    health
        .reconfigure(
            RuntimeHealthPolicy {
                cooldown: Duration::from_secs(10),
                ..stricter
            },
            later,
        )
        .unwrap();
    let probe = health.admit(later).unwrap();
    health.reconfigure(original, later).unwrap();
    assert!(health.admit(later).is_none());
    health.complete_probe(probe, later, false);
    assert_eq!(health.report(later).state, RuntimeHealthState::Degraded);
    assert!(health.admit(later).is_some());
}

fn record(health: &mut RuntimeHealth, now: Instant, latency: Duration, failed: bool) {
    let admission = health.admit(now).unwrap();
    health.record(admission, now + latency, failed);
}

#[test]
fn default_threshold_is_strict_and_expiration_is_rolling() {
    let mut health = RuntimeHealth::new(RuntimeHealthPolicy::default()).unwrap();
    let now = Instant::now();
    for _ in 0..19 {
        record(&mut health, now, Duration::ZERO, false);
    }
    record(&mut health, now, Duration::ZERO, true);
    let report = health.report(now);
    assert_eq!(report.samples, 20);
    assert_eq!(report.error_rate, 0.05);
    assert_eq!(report.state, RuntimeHealthState::Healthy);
    let expired = now + Duration::from_secs(300);
    assert_eq!(health.report(expired).samples, 0);
    record(&mut health, expired, Duration::ZERO, true);
    assert_eq!(health.report(expired).state, RuntimeHealthState::Unhealthy);
}

#[test]
fn learned_baseline_uses_only_mature_successes_then_remains_fixed() {
    let mut health = RuntimeHealth::new(RuntimeHealthPolicy::default()).unwrap();
    let start = Instant::now();
    for index in 0..19 {
        record(
            &mut health,
            start + Duration::from_secs(index),
            Duration::from_millis(10),
            false,
        );
    }
    let second_window = start + Duration::from_secs(319);
    assert_eq!(health.report(second_window).baseline, None);
    for index in 0..20 {
        record(
            &mut health,
            second_window + Duration::from_secs(index),
            Duration::from_millis(10),
            false,
        );
    }
    let mature = second_window + Duration::from_secs(20);
    assert_eq!(
        health.report(mature).baseline,
        Some(Duration::from_millis(10))
    );
    record(&mut health, mature, Duration::from_millis(20), false);
    let end = mature + Duration::from_millis(30);
    assert_eq!(health.report(end).state, RuntimeHealthState::Healthy);
    record(&mut health, end, Duration::from_millis(21), false);
    let end = end + Duration::from_millis(21);
    assert_eq!(health.report(end).state, RuntimeHealthState::Unhealthy);
    assert_eq!(health.report(end).baseline, Some(Duration::from_millis(10)));
}

#[test]
fn baseline_maturity_does_not_discard_error_rate_history_or_in_flight_calls() {
    let mut health = RuntimeHealth::new(RuntimeHealthPolicy::default()).unwrap();
    let start = Instant::now();
    let in_flight = health.admit(start).unwrap();
    for index in 0..20 {
        record(
            &mut health,
            start + Duration::from_millis(index),
            Duration::from_millis(10),
            false,
        );
    }
    let now = start + Duration::from_millis(30);
    // 校准后的第一个样本也应和窗口内已有的 20 次成功一起计算错误率。
    record(&mut health, now, Duration::ZERO, true);
    assert_eq!(health.report(now).state, RuntimeHealthState::Healthy);
    health.record(in_flight, now, true);
    assert_eq!(health.report(now).state, RuntimeHealthState::Unhealthy);
}

#[test]
fn active_probe_is_exclusive_and_separate_from_business_statistics() {
    let mut health = RuntimeHealth::new(RuntimeHealthPolicy::default()).unwrap();
    let start = Instant::now();
    let old = health.admit(start).unwrap();
    record(&mut health, start, Duration::ZERO, true);
    assert_eq!(health.report(start).breaker, RuntimeBreakerState::Open);
    assert_eq!(health.next_probe_in(start), Some(Duration::from_secs(60)));
    let first_probe = start + Duration::from_secs(60);
    assert_eq!(
        health.admission_kind(first_probe),
        Some(HealthAdmissionKind::Probe)
    );
    let probe = health.admit(first_probe).unwrap();
    assert_eq!(
        health.report(first_probe).breaker,
        RuntimeBreakerState::HalfOpen
    );
    assert_eq!(health.next_probe_in(first_probe), None);
    assert!(health.admit(first_probe).is_none());
    health.record(old, first_probe, true);
    health.complete_probe(probe, first_probe, true);
    assert_eq!(
        health.next_probe_in(first_probe),
        Some(Duration::from_secs(60))
    );
    let ready = first_probe + Duration::from_secs(60);
    let probe = health.admit(ready).unwrap();
    health.cancel(probe);
    assert_eq!(health.next_probe_in(ready), Some(Duration::ZERO));
    for count in 0..3 {
        let probe = health.admit(ready).unwrap();
        health.complete_probe(probe, ready, false);
        if count < 2 {
            assert_eq!(health.report(ready).state, RuntimeHealthState::Degraded);
            assert_eq!(health.next_probe_in(ready), Some(Duration::ZERO));
        }
    }
    let report = health.report(ready);
    assert_eq!(report.state, RuntimeHealthState::Healthy);
    assert_eq!(report.breaker, RuntimeBreakerState::Closed);
    assert_eq!(report.window, Duration::from_secs(300));
    assert_eq!(report.samples, 2);
    assert_eq!(report.error_rate, 1.0);
    assert_eq!(
        health.admission_kind(ready),
        Some(HealthAdmissionKind::Regular)
    );
    assert_eq!(health.next_probe_in(ready), None);
}

#[test]
fn high_volume_preserves_rolling_metrics_without_one_entry_per_call() {
    let mut health = RuntimeHealth::new(RuntimeHealthPolicy {
        latency_baseline: LatencyBaseline::Disabled,
        ..RuntimeHealthPolicy::default()
    })
    .unwrap();
    let start = Instant::now();
    for bucket in 0..300 {
        let now = start + Duration::from_secs(bucket);
        for _ in 0..999 {
            record(&mut health, now, Duration::ZERO, false);
        }
        record(&mut health, now, Duration::ZERO, true);
    }
    let now = start + Duration::from_secs(299);
    let report = health.report(now);
    assert_eq!(report.samples, 300_000);
    assert_eq!(report.state, RuntimeHealthState::Healthy);
    assert_eq!(report.error_rate, 0.001);
    assert_eq!(report.p95_latency_ms, 0.0);
    assert_eq!(health.window.bucket_count(), 300);
    let now = start + Duration::from_secs(599);
    assert_eq!(health.report(now).samples, 0);
    assert_eq!(health.window.bucket_count(), 0);
}

#[test]
fn resizes_under_load_without_extending_ancient_failures_or_exceeding_bucket_limit() {
    let original = RuntimeHealthPolicy {
        error_rate_percent: 100,
        window: Duration::from_secs(5),
        latency_baseline: LatencyBaseline::Disabled,
        ..Default::default()
    };
    let smaller = RuntimeHealthPolicy {
        window: Duration::from_millis(1),
        ..original
    };
    let time = Instant::now();
    let mut health = RuntimeHealth::new(original).unwrap();
    record(&mut health, time, Duration::ZERO, true);
    health.reconfigure(smaller, time).unwrap();
    for tick in 1..=4_000 {
        let step = time + Duration::from_millis(tick * 2);
        record(&mut health, step, Duration::ZERO, false);
        assert!(health.window.bucket_count() <= 301);
    }
    let now = time + Duration::from_secs(8);
    health.reconfigure(original, now).unwrap();
    let report = health.report(now);
    assert_eq!(report.error_rate, 0.0);
    assert!((2_499..=2_530).contains(&report.samples), "{report:?}");
}

#[test]
fn partially_expired_bucket_is_retained_only_until_its_last_sample_expires() {
    let mut health = RuntimeHealth::new(RuntimeHealthPolicy::default()).unwrap();
    let start = Instant::now();
    record(&mut health, start, Duration::ZERO, false);
    let last_in_first_bucket = start + Duration::from_millis(999);
    record(&mut health, last_in_first_bucket, Duration::ZERO, false);
    for bucket in 1..=300 {
        record(
            &mut health,
            start + Duration::from_secs(bucket),
            Duration::ZERO,
            false,
        );
    }
    assert_eq!(health.window.bucket_count(), 301);
    health.report(last_in_first_bucket + Duration::from_secs(300));
    assert_eq!(health.window.bucket_count(), 300);
}
