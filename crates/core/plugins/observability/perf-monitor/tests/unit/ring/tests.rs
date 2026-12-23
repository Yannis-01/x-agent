//! 环形缓冲的单元测试：容量淘汰、快照正序与长度。

use crate::events::{PerfEvent, build_sample};
use crate::ring::RingBuffer;

fn event(ts_ms: f64) -> PerfEvent {
    build_sample(ts_ms, 1, 100, 0)
}

fn ts(event: &PerfEvent) -> f64 {
    match event {
        PerfEvent::Sample(sample) => sample.ts,
        _ => panic!("expected a sample event"),
    }
}

/// UT for capacity eviction
/// # Brief
/// Push four events into a capacity-three buffer; only the last three survive.
#[test]
fn ut_capacity_eviction_keeps_the_newest() {
    let mut ring = RingBuffer::new(3);
    for ts in [100.0, 200.0, 300.0, 400.0] {
        ring.push(event(ts));
    }
    let snapshot = ring.snapshot();
    assert_eq!(3, snapshot.len());
    let stamps: Vec<f64> = snapshot.iter().map(ts).collect();
    assert_eq!(vec![200.0, 300.0, 400.0], stamps);
}

/// UT for underfull buffers
/// # Brief
/// Push fewer events than the capacity; all survive in push order.
#[test]
fn ut_snapshot_preserves_push_order() {
    let mut ring = RingBuffer::new(5);
    ring.push(event(100.0));
    ring.push(event(200.0));
    let snapshot = ring.snapshot();
    assert_eq!(2, snapshot.len());
    assert_eq!(100.0, ts(&snapshot[0]));
    assert_eq!(200.0, ts(&snapshot[1]));
}

/// UT for capacity one
/// # Brief
/// Push twice into a capacity-one buffer; only the newest survives.
#[test]
fn ut_capacity_one_keeps_only_the_newest() {
    let mut ring = RingBuffer::new(1);
    ring.push(event(100.0));
    ring.push(event(200.0));
    let snapshot = ring.snapshot();
    assert_eq!(1, snapshot.len());
    assert_eq!(200.0, ts(&snapshot[0]));
}
