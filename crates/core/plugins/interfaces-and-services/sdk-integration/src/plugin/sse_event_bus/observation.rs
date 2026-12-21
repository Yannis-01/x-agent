//! A subscription is a child of its HTTP handshake, never a parent of the
//! business events delivered on that connection.
use agent_observation::{Context, current_context};
use core_runtime_services::http_server::SSE_TRACE_NEGOTIATED;

pub(super) struct Subscription {
    pub context: Context,
    pub negotiated: bool,
}

impl Subscription {
    pub fn start(global: bool) -> Self {
        let context = match current_context() {
            Some(parent) => parent.span("sse.subscription"),
            None => Context::root("agent-core", "sse.subscription"),
        };
        let negotiated = SSE_TRACE_NEGOTIATED.try_with(|v| *v).unwrap_or(false);
        context.set_attribute("sse.global", global);
        context.set_attribute("sse.trace_negotiated", negotiated);
        context.record_start();
        Self {
            context,
            negotiated,
        }
    }

    pub fn failed(&self, reason: &'static str) {
        self.context.set_attribute("error.type", reason);
        self.context.complete("failed");
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        // Includes a socket closed while waiting for the next event. Completion
        // is idempotent if the stream has already terminated or reset.
        self.context.complete("cancelled");
    }
}
