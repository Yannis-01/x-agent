//! A slow collector must not let a burst of child operations crowd out every run.
//! Keep summary capacity separate and prefer it at each new dispatch opportunity.
use crate::wire::Span;
use tokio::sync::mpsc;

pub(crate) struct Output {
    pub roots: mpsc::Sender<Span>,
    pub children: mpsc::Sender<Span>,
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
        Output { roots, children },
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
