//! Capture identity before spawning. Tokio restores the prior scope on every
//! poll, including cancellation. Two sibling futures may share a worker thread.
use super::{Keys, Sink};
use std::{
    future::Future,
    sync::{Arc, Weak},
};

#[derive(Clone)]
struct Bound {
    keys: Keys,
    // A task left over from a retired mount must never reach a new destination.
    owner: Weak<dyn Fn(super::Diagnostic) + Send + Sync>,
}

tokio::task_local!(static ACTIVE: Option<Box<Bound>>);

pub(super) fn accepts(sink: &Sink) -> bool {
    ACTIVE
        .try_with(|scope| {
            scope
                .as_ref()
                .is_none_or(|s| std::ptr::addr_eq(s.owner.as_ptr(), Arc::as_ptr(sink)))
        })
        .unwrap_or(true)
}

/// Contains only logical keys. The OTel projector owns the actual trace and span IDs.
pub struct Scope(Option<Box<Bound>>);

impl Scope {
    pub fn run(session: &str, run: &str) -> Self {
        Self(super::receiver().map(|sink| {
            Box::new(Bound {
                owner: Arc::downgrade(&sink),
                keys: Keys {
                    session_id: Some(super::id(session)),
                    run_id: Some(super::id(run)),
                    ..Default::default()
                },
            })
        }))
    }

    pub fn current() -> Self {
        Self(ACTIVE.try_with(Clone::clone).ok().flatten())
    }

    pub fn turn(mut self, turn: &str) -> Self {
        if let Some(bound) = &mut self.0 {
            let keys = &mut bound.keys;
            keys.turn_id = Some(super::id(turn));
        }
        self
    }

    pub fn tool(mut self, call: &str) -> Self {
        if let Some(bound) = &mut self.0 {
            let keys = &mut bound.keys;
            keys.call_id = Some(super::id(call));
            keys.model = false;
            keys.context = false;
        }
        self
    }

    pub fn model(mut self) -> Self {
        if let Some(bound) = &mut self.0 {
            let keys = &mut bound.keys;
            keys.model = true;
        }
        self
    }

    pub fn context(mut self) -> Self {
        if let Some(bound) = &mut self.0 {
            let keys = &mut bound.keys;
            keys.context = true;
        }
        self
    }

    pub fn during<F: Future>(self, work: F) -> impl Future<Output = F::Output> {
        ACTIVE.scope(self.0, work)
    }
}

impl Keys {
    pub(crate) fn inherit(&mut self) {
        let _ = ACTIVE.try_with(|scope| {
            let Some(outer) = scope.as_ref().map(|s| &s.keys) else {
                return;
            };
            // Explicit identity always wins. An event about a *different* user
            // session, run, turn or tool must not inherit the caller's IDs.
            for (local, parent) in [
                (&self.session_id, &outer.session_id),
                (&self.run_id, &outer.run_id),
                (&self.turn_id, &outer.turn_id),
                (&self.call_id, &outer.call_id),
            ] {
                if local
                    .as_ref()
                    .zip(parent.as_ref())
                    .is_some_and(|(a, b)| a != b)
                {
                    return;
                }
            }
            self.session_id = self.session_id.take().or_else(|| outer.session_id.clone());
            self.run_id = self.run_id.take().or_else(|| outer.run_id.clone());
            self.turn_id = self.turn_id.take().or_else(|| outer.turn_id.clone());
            self.call_id = self.call_id.take().or_else(|| outer.call_id.clone());
            self.model |= outer.model;
            self.context |= outer.context;
        });
    }
}
