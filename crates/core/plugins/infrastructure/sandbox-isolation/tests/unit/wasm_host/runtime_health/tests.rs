use super::*;
use codeagent_plugin_extension_management::{LatencyBaseline, RuntimeBreakerState};

#[test]
fn latency_window_uses_nearest_rank_and_expires() {
    let start = Instant::now();
    let health = WasiRuntimeHealth::new(RuntimeHealthPolicy {
        latency_baseline: LatencyBaseline::Fixed(Duration::from_millis(10)),
        ..RuntimeHealthPolicy::default()
    })
    .unwrap();

    for offset in 0..19 {
        let admitted = start + Duration::from_secs(offset);
        health
            .admit_call(admitted)
            .unwrap()
            .record(admitted + Duration::from_millis(10), false);
    }
    let admitted = start + Duration::from_secs(19);
    health
        .admit_call(admitted)
        .unwrap()
        .record(admitted + Duration::from_millis(21), false);
    let report = health.report(admitted + Duration::from_millis(21)).unwrap();
    assert_eq!(report.breaker, RuntimeBreakerState::Closed);
    assert_eq!(report.samples, 20);
    assert_eq!(report.p95_latency_ms, 10.0);

    let admitted = start + Duration::from_secs(20);
    let end = admitted + Duration::from_millis(21);
    health.admit_call(admitted).unwrap().record(end, false);
    let report = health.report(end).unwrap();
    assert_eq!(report.breaker, RuntimeBreakerState::Open);
    assert_eq!(report.p95_latency_ms, 21.0);
    assert_eq!(
        health
            .report(end + Duration::from_secs(300))
            .unwrap()
            .samples,
        0
    );
}

#[test]
fn cooling_down_allows_only_one_probe_and_cancellation_is_unscored() {
    let start = Instant::now();
    let health = WasiRuntimeHealth::new(RuntimeHealthPolicy::default()).unwrap();
    drop(health.admit_call(start).unwrap());
    assert_eq!(health.report(start).unwrap().samples, 0);

    health.admit_call(start).unwrap().record(start, true);
    let last_closed = start + Duration::from_secs(59);
    assert_eq!(
        health.next_probe_in(last_closed),
        Some(Duration::from_secs(1))
    );
    assert!(health.admit_probe(last_closed).is_none());
    assert!(health.admit_call(last_closed).is_none());

    let probe_start = start + Duration::from_secs(60);
    let cancelled = health.admit_probe(probe_start).unwrap();
    assert!(health.admit_probe(probe_start).is_none());
    assert!(health.admit_call(probe_start).is_none());
    drop(cancelled);
    health
        .admit_probe(probe_start)
        .unwrap()
        .record(probe_start, true);
    assert_eq!(health.report(probe_start).unwrap().samples, 1);
    assert_eq!(
        health.next_probe_in(probe_start),
        Some(Duration::from_secs(60))
    );

    let recovery = start + Duration::from_secs(120);
    for index in 0..3 {
        let now = recovery + Duration::from_secs(index);
        assert!(health.admit_call(now).is_none());
        health.admit_probe(now).unwrap().record(now, false);
    }
    let end = recovery + Duration::from_secs(2);
    assert_eq!(
        health.report(end).unwrap().breaker,
        RuntimeBreakerState::Closed
    );
    assert_eq!(health.report(end).unwrap().samples, 1);
    assert!(health.admit_call(end).is_some());
}

#[test]
fn policy_update_reuses_samples_and_the_original_cooldown_start() {
    let start = Instant::now();
    let mut policy = RuntimeHealthPolicy {
        error_rate_percent: 60,
        ..RuntimeHealthPolicy::default()
    };
    let health = WasiRuntimeHealth::new(policy).unwrap();
    health.admit_call(start).unwrap().record(start, false);
    health.admit_call(start).unwrap().record(start, true);
    let in_flight = health.admit_call(start).unwrap();

    let changed = start + Duration::from_secs(10);
    policy.error_rate_percent = 5;
    health.reconfigure(policy, changed).unwrap();
    let report = health.report(changed).unwrap();
    assert_eq!(report.breaker, RuntimeBreakerState::Open);
    assert_eq!((report.samples, report.error_rate), (2, 0.5));
    in_flight.record(changed, false);

    let subsequent = start + Duration::from_secs(20);
    policy.cooldown = Duration::from_secs(15);
    health.reconfigure(policy, subsequent).unwrap();
    assert_eq!(
        health.next_probe_in(subsequent),
        Some(Duration::from_secs(5))
    );
    assert_eq!(health.report(subsequent).unwrap().samples, 3);
}
