//! The service lifetime is not a trace. Scope only bootstrap work to the process parent.
use super::{Observability, TARGET};
use agent_observation::{Context, TraceParent, in_turn};
use std::env;

impl Observability {
    /// Begin after subscriber installation so the start event reaches local diagnostics.
    pub fn startup(&self) -> Startup {
        Startup::begin(
            env::var("TRACEPARENT").ok().as_deref(),
            env::var("TRACESTATE").ok().as_deref(),
            self.providers.is_some(),
        )
    }
}

/// Ends on service readiness or any early return from bootstrap.
#[must_use]
pub struct Startup {
    root: Operation,
}

impl Startup {
    fn begin(parent: Option<&str>, state: Option<&str>, export_enabled: bool) -> Self {
        let parsed = parent.and_then(|value| TraceParent::parse_with_tracestate(value, state));
        let root = Context::process_start("agent-core", "core.startup", parsed.as_ref());
        let startup = Self {
            root: Operation::start(root),
        };
        startup.root.0.in_scope(|| {
            if parent.is_some() && parsed.is_none() {
                tracing::warn!(target: TARGET, "startup_traceparent_rejected");
            }
            tracing::info!(target: TARGET, export_enabled, "service_starting");
        });
        startup
    }

    /// Scope each poll, not the executor thread or the long-lived service returned by open.
    pub async fn open<T, E>(&self, future: impl Future<Output = Result<T, E>>) -> Result<T, E> {
        let open = Operation::start(self.root.0.span("core.service.open"));
        let result = in_turn(Some(open.0.clone()), future).await;
        if result.is_ok() {
            open.0.complete("completed");
        }
        result
    }

    pub fn ready(self, notify: impl FnOnce()) {
        self.root.0.in_scope(notify);
        self.root.0.complete("completed");
    }
}

struct Operation(Context);

impl Operation {
    fn start(context: Context) -> Self {
        context.record_start();
        Self(context)
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        // complete is idempotent, including after success or a cancelled future.
        self.0.complete("failed");
    }
}

#[cfg(test)]
#[path = "../../tests/unit/observability/startup.rs"]
mod tests;
