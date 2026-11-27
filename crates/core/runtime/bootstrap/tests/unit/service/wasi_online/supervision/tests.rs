//! 暂无来宾结果时归还探测许可，确切的来宾故障才启动新冷却周期。

use super::*;
use crate::wasi_tool::invocation::WasiCallError;
use codeagent_plugin_sandbox_isolation::wasm_host::{HostError, ResourceKind, WasiRuntimeHealth};

#[test]
fn a_deferred_probe_can_retry_at_once_but_a_guest_fault_restarts_cooldown() {
    let policy = RuntimeHealthPolicy::default();
    let health = WasiRuntimeHealth::new(policy).unwrap();
    let start = Instant::now().into_std();
    health.admit_call(start).unwrap().record(start, true);
    let cooled = start + policy.cooldown;

    for failure in [
        HostError::ResourceExhausted(ResourceKind::Concurrency),
        HostError::ResourceExhausted(ResourceKind::Deadline),
        HostError::Cancelled,
        HostError::Engine("fixture".into()),
    ] {
        let deferred = WasiCallError::from_host(failure).probe_outcome();
        assert_eq!(deferred, WasiProbeOutcome::Deferred);
        complete_probe(health.admit_probe(cooled).unwrap(), deferred, cooled, true);
    }
    let another = health.admit_probe(cooled).expect("宿主忙不能重开冷却");
    let invalid = WasiCallError::from_host(HostError::GuestTrap("fixture".into()));
    complete_probe(another, invalid.probe_outcome(), cooled, true);
    assert!(health.admit_probe(cooled).is_none());
    assert_eq!(health.next_probe_in(cooled), Some(policy.cooldown));
    assert_eq!(health.report(cooled).unwrap().samples, 1);
}

#[test]
fn a_probe_that_finishes_after_policy_closes_does_not_restart_cooldown() {
    let policy = RuntimeHealthPolicy::default();
    let health = WasiRuntimeHealth::new(policy).unwrap();
    let start = Instant::now().into_std();
    health.admit_call(start).unwrap().record(start, true);
    let cooled = start + policy.cooldown;

    let sample = health.admit_probe(cooled).unwrap();
    assert_eq!(
        complete_probe(sample, WasiProbeOutcome::GuestFailed, cooled, false),
        WasiProbeOutcome::Deferred
    );
    assert_eq!(health.next_probe_in(cooled), Some(Duration::ZERO));

    let sample = health.admit_probe(cooled).unwrap();
    assert_eq!(
        complete_probe(sample, WasiProbeOutcome::GuestFailed, cooled, true),
        WasiProbeOutcome::GuestFailed
    );
    assert_eq!(health.next_probe_in(cooled), Some(policy.cooldown));
}
