//! One span per physical call, not per waiter or per prepare/invoke phase.
use agent_observation::{Context, ToolObservation, ToolOutcome as Outcome};
use std::sync::Mutex;
use tool_execution_contracts::{
    ToolCall, ToolName, ToolOutcome, ToolRuntimeError, ToolRuntimeFuture,
};

// Unlike ToolName, the wire identifier is an arbitrary string. Do not echo
// paths, command lines or other free-form values even on validation failures.
pub(super) fn call_id(id: &str) -> &str {
    if (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        id
    } else {
        "redacted"
    }
}

pub(super) struct CallTrace(Mutex<Option<ToolObservation>>);

impl CallTrace {
    pub(super) fn start(id: &str, name: &ToolName) -> Self {
        let observation = agent_observation::current_context()
            .map(|parent| ToolObservation::start(&parent, call_id(id), Some(name.as_str())));
        Self(Mutex::new(observation))
    }

    pub(super) fn context(&self) -> Option<Context> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()?
            .context()
    }

    pub(super) fn finish(&self, result: Result<&ToolOutcome, &ToolRuntimeError>) {
        // Release the lock before calling the exporter. The SDK owns the
        // unknown-outcome fallback if the entire call is dropped unfinished.
        let observation = self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(observation) = observation else {
            return;
        };
        let (outcome, code) = match result {
            Ok(ToolOutcome::Completed(output)) if output.is_error => {
                (Outcome::Failed, Some("TOOL_REPORTED_ERROR"))
            }
            Ok(ToolOutcome::Completed(_)) => (Outcome::Succeeded, None),
            Ok(ToolOutcome::Denied { code, .. }) if code.as_deref() == Some("policy_denied") => {
                (Outcome::Rejected, Some("TOOL_POLICY_DENIED"))
            }
            Ok(ToolOutcome::Denied { .. }) => (Outcome::Rejected, Some("TOOL_REJECTED")),
            Ok(ToolOutcome::Deferred { .. }) => (Outcome::Skipped, None),
            Err(ToolRuntimeError::Cancelled) => (Outcome::Cancelled, Some("TOOL_CANCELLED")),
            Err(ToolRuntimeError::Timeout) => (Outcome::Failed, Some("TOOL_TIMEOUT")),
            Err(ToolRuntimeError::Unavailable) => {
                (Outcome::Failed, Some("TOOL_RUNTIME_UNAVAILABLE"))
            }
            Err(ToolRuntimeError::Execution { .. }) => {
                (Outcome::Failed, Some("TOOL_EXECUTION_FAILED"))
            }
            Err(ToolRuntimeError::NotFound { .. }) => {
                (Outcome::Rejected, Some("TOOL_NOT_REGISTERED"))
            }
            Err(_) => (Outcome::Rejected, Some("TOOL_REJECTED")),
        };
        observation.finish(outcome, code);
    }
}

/// Only for failures that never reach the engine. Capture the parent on
/// poll, as the caller may scope an already constructed preparation future.
pub(super) fn refused<T>(call: ToolCall, error: ToolRuntimeError) -> ToolRuntimeFuture<'static, T> {
    Box::pin(async move {
        CallTrace::start(call.call_id.as_str(), &call.name).finish(Err(&error));
        Err(error)
    })
}
