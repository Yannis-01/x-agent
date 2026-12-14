//! Choosing a backend and owning the runs in flight.
//!
//! This is the execution plugin's whole policy: try the backends in order,
//! take the first one that is installed and accepts the request, and refuse a
//! new run when too many are already running. What a refusal or a dropped
//! restriction means is left to the caller.

use crate::backend::{SharedBackend, effective_mode};
use sandbox_execution_contracts::{
    Implementation, Mode, RunFuture, SandboxAssessment, SandboxDecision, SandboxProcess,
    SandboxRunOutcome, SandboxRunRequest, SandboxRuntime, SandboxStartError, SandboxUnavailable,
    assess, required_mode_for_request, start_mode, without,
};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

/// Bounds the runs in flight. One run more is refused, never queued.
#[derive(Debug)]
pub struct InFlightGate {
    in_flight: AtomicUsize,
    max_in_flight: usize,
}

impl InFlightGate {
    fn new(max_in_flight: usize) -> Self {
        Self {
            in_flight: AtomicUsize::new(0),
            max_in_flight: max_in_flight.max(1),
        }
    }

    fn admit<'a>(&'a self) -> Result<Admission<'a>, SandboxStartError> {
        let in_flight = self.in_flight.fetch_add(1, Ordering::AcqRel);
        if in_flight >= self.max_in_flight {
            self.in_flight.fetch_sub(1, Ordering::AcqRel);
            return Err(SandboxStartError::Busy);
        }
        Ok(Admission { gate: self })
    }
}

/// One admitted run; dropping it gives the slot back.
struct Admission<'a> {
    gate: &'a InFlightGate,
}

impl Drop for Admission<'_> {
    fn drop(&mut self) {
        self.gate.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The runtime over this machine's backends.
pub struct LocalSandboxRuntime {
    backends: Vec<SharedBackend>,
    gate: Arc<InFlightGate>,
}

impl LocalSandboxRuntime {
    /// `max_in_flight` bounds concurrent runs; `backends` are tried in order.
    pub fn new(backends: Vec<SharedBackend>, max_in_flight: usize) -> Self {
        Self {
            backends,
            gate: Arc::new(InFlightGate::new(max_in_flight)),
        }
    }

    /// The first installed backend that accepts `request`, and the mode the
    /// request would run in there (`None` for a sandbox without modes).
    fn select(
        &self,
        request: &SandboxRunRequest,
    ) -> Result<(SharedBackend, Option<Mode>), SandboxUnavailable> {
        let mut last = SandboxUnavailable::NotInstalled;
        for backend in &self.backends {
            if let Err(reason) = backend.installed() {
                last = reason;
                continue;
            }
            match backend.accepts(request) {
                Ok(()) => {
                    let mode = (backend.implementation() == Implementation::WinRestricted)
                        .then(|| effective_mode(backend.as_ref(), request));
                    return Ok((Arc::clone(backend), mode));
                }
                Err(reason) => last = reason,
            }
        }
        Err(last)
    }
}

impl SandboxRuntime for LocalSandboxRuntime {
    fn assess(
        &self,
        request: Arc<SandboxRunRequest>,
    ) -> Pin<Box<dyn Future<Output = Result<SandboxAssessment, SandboxUnavailable>> + Send + '_>>
    {
        Box::pin(async move {
            request
                .validate()
                .map_err(|error| SandboxUnavailable::InvalidRequest(error.to_string()))?;
            let (backend, mode) = self.select(&request)?;
            // A program that only one mode can start must not be handed to the
            // other one, where it would fail after it has already been started.
            if let Some(start) = start_mode(&request)
                && backend.implementation() == Implementation::WinRestricted
                && !backend.mode_available(start)
            {
                return Err(SandboxUnavailable::ModeUnavailable(start));
            }
            let required = required_mode_for_request(&request);
            // A background command gets Unelevated whatever its restrictions
            // need, so the mode it needs is not the one it gets.
            let required_available = backend.mode_available(required)
                && mode.is_none_or(|mode| mode == required);
            Ok(assess(
                &request,
                backend.implementation(),
                mode,
                required_available,
            ))
        })
    }

    fn run(&self, request: Arc<SandboxRunRequest>, decision: SandboxDecision) -> RunFuture<'_> {
        Box::pin(async move {
            if !decision.proceed {
                return Err(SandboxStartError::Rejected(
                    "the caller declined the sandbox run".into(),
                ));
            }
            request
                .validate()
                .map_err(|error| SandboxStartError::Rejected(error.to_string()))?;
            let (backend, _) = self.select(&request).map_err(|reason| {
                SandboxStartError::Rejected(format!("no sandbox can run the command: {reason}"))
            })?;
            // The admission gives the slot back by itself if starting fails.
            let admission = self.gate.admit()?;
            let mut runnable = (*request).clone();
            runnable.restrictions = without(&request.restrictions, &decision.dropped);
            let started = backend.run(Arc::new(runnable)).await?;
            // From here the started run owns the slot.
            std::mem::forget(admission);
            Ok(Box::new(Guarded {
                gate: Arc::clone(&self.gate),
                started,
            }) as Box<dyn SandboxProcess>)
        })
    }
}
/// A started run that gives its in-flight slot back once it is no longer held.
struct Guarded {
    gate: Arc<InFlightGate>,
    started: Box<dyn SandboxProcess>,
}

impl Drop for Guarded {
    fn drop(&mut self) {
        self.gate.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

impl SandboxProcess for Guarded {
    fn wait(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<SandboxRunOutcome, SandboxStartError>> + Send + '_>>
    {
        self.started.wait()
    }

    fn terminate(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<SandboxRunOutcome, SandboxStartError>> + Send + '_>>
    {
        self.started.terminate()
    }
}

#[cfg(test)]
#[path = "../tests/unit/registry.rs"]
mod tests;
