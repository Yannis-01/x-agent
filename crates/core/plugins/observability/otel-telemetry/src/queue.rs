//! A slow collector must not let a burst of child operations crowd out every run.
//! Keep summary capacity separate and prefer it at each new dispatch opportunity.
use crate::{signals::Observation, wire::Span};
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use tokio::sync::mpsc;

pub(crate) struct Output {
    pub traces: bool,
    pub checkpoint_starts: bool,
    pub journal: Option<std::cell::RefCell<crate::spool::Batch>>,
    pub roots: mpsc::Sender<Span>,
    pub signals: Option<mpsc::Sender<Observation>>,
    pub children: mpsc::Sender<Span>,
}

impl Output {
    pub fn business(&self, log: LogRecord, counts: &crate::diagnostics::Diagnostics) {
        if let Some(batch) = &self.journal {
            batch.borrow_mut().logs.push(log);
        } else if let Some(tx) = &self.signals
            && (tx.capacity() <= tx.max_capacity() / 2
                || tx.try_send(Observation::Business(log)).is_err())
        {
            counts.business_overflow.inc();
        }
    }

    pub fn started(&self, span: &crate::wire::OpenSpan) {
        if self.checkpoint_starts
            && let Some(batch) = &self.journal
        {
            batch.borrow_mut().open(span.checkpoint());
        }
    }

    /// Durable batches fan out *after* their transaction. Volatile exporters
    /// retain the separate root and child capacity of the original path.
    pub fn record(
        &self,
        span: Span,
        queue: &mpsc::Sender<Span>,
        counts: &crate::diagnostics::Diagnostics,
    ) -> Option<Span> {
        if let Some(batch) = &self.journal {
            batch.borrow_mut().finish(span);
            None
        } else {
            Some(self.observe(span, queue, counts))
        }
    }

    // Fan out before trace backpressure. Span contains only the fixed projection,
    // never the source event. The projector runs outside the notification callback.
    pub fn observe(
        &self,
        mut span: Span,
        queue: &mpsc::Sender<Span>,
        counts: &crate::diagnostics::Diagnostics,
    ) -> Span {
        // One producer and FIFO receivers. Reserve at most 32 body-bearing
        // entries per queue (2 x 128 KiB each), retaining links during outages.
        if queue.max_capacity() - queue.capacity() >= 32 {
            let before = span.attributes.len();
            span.attributes
                .retain(|a| !a.key.starts_with("langfuse.observation."));
            if before != span.attributes.len() {
                span.attributes
                    .push(crate::wire::text("codeagent.body.omitted", "backpressure"));
            }
        }
        if let Some(tx) = &self.signals {
            if let Ok(slot) = tx.try_reserve() {
                // Observation bodies are trace-only. Do not even copy them into
                // the metrics/logs queue, including during prolonged backpressure.
                slot.send(Observation::Span(Span {
                    name: span.name.clone(),
                    trace_id: span.trace_id.clone(),
                    span_id: span.span_id.clone(),
                    flags: span.flags,
                    start_time_unix_nano: span.start_time_unix_nano,
                    end_time_unix_nano: span.end_time_unix_nano,
                    status: span.status.clone(),
                    attributes: span
                        .attributes
                        .iter()
                        .filter(|a| !a.key.starts_with("langfuse."))
                        .cloned()
                        .collect(),
                    ..Default::default()
                }));
            } else {
                counts.signal_overflow.inc();
            }
        }
        span
    }
}

pub(crate) struct Queues {
    pub roots: mpsc::Receiver<Span>,
    pub children: mpsc::Receiver<Span>,
    streak: usize,
}

pub(crate) fn channels(runs: usize, operations: usize) -> (Output, Queues) {
    let (roots, summaries) = mpsc::channel(runs);
    let (children, spans) = mpsc::channel(operations);
    (
        Output {
            traces: true,
            checkpoint_starts: false,
            journal: None,
            roots,
            children,
            signals: None,
        },
        Queues {
            roots: summaries,
            children: spans,
            streak: 0,
        },
    )
}

impl Queues {
    pub async fn recv(&mut self) -> Option<Span> {
        // Avoid starving children while many short runs finish at once.
        const MAX_BURST: usize = 32;
        if self.streak >= MAX_BURST
            && let Ok(span) = self.children.try_recv()
        {
            self.streak = 0;
            return Some(span);
        }
        tokio::select! {
            biased;
            Some(span) = self.roots.recv() => {
                self.streak = self.streak.saturating_add(1);
                Some(span)
            }
            Some(span) = self.children.recv() => {
                self.streak = 0;
                Some(span)
            }
            else => None,
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/queue.rs"]
mod tests;
