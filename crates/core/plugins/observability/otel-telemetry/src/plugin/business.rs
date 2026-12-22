//! Own the process receiver only for the lifetime of a Logs-enabled Core mount.
use crate::{
    diagnostics::Diagnostics,
    trace::{Event, Fact},
};
use std::{
    sync::Arc,
    time::{Instant, SystemTime},
};
use tokio::sync::mpsc;

pub(super) fn subscribe(
    tx: mpsc::Sender<Event>,
    stats: Arc<Diagnostics>,
) -> agent_telemetry::Subscription {
    agent_telemetry::subscribe(move |diagnostic| {
        // Put both inputs on one FIFO so a log emitted between two notifications
        // can resolve the active span. Reserve most capacity for lifecycle events.
        let Ok(slot) = tx.try_reserve() else {
            stats.business_overflow.inc();
            return;
        };
        if tx.capacity() < tx.max_capacity() * 3 / 4 {
            stats.business_overflow.inc();
            return;
        }
        slot.send(Event {
            fact: Fact::Business(Box::new(diagnostic)),
            at: SystemTime::now(),
            tick: Instant::now(),
        });
    })
}
