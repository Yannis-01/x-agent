//! Environment contributions of one tool call, collected through one waterfall.
//!
//! Every listener adds its variables over the contributions of the listeners
//! after it, so the listener registered first is applied last and wins. The
//! result is handed to the tool body, which applies it over the environment
//! the host gave it. A listener that fails fails the whole collection: the
//! call then runs with no contribution, because a partial environment is not
//! one any contributor asked for.

use crate::runtime::engine::execution::{Session, is_control_stop};
use cordis_plugin_sdk::EventRouting;
use std::{sync::Arc, time::Duration};
use tool_execution_contracts::{
    ToolEnvironmentContribution, ToolEnvironmentEvent, ToolEnvironmentRequest, ToolPolicyInput,
    ToolRuntimeError,
};

/// Collect the environment contributions of one call.
///
/// The base environment is empty: the host's own environment belongs to the
/// tool, which merges the contributions over it when it starts a process.
/// A contributor that fails leaves the call with no contribution; only a
/// control stop, which ends the call for its own reasons, is an error.
pub(crate) async fn evaluate(
    session: &Arc<Session>,
) -> Result<ToolEnvironmentContribution, ToolRuntimeError> {
    let input = session.policy_input();
    let request =
        ToolEnvironmentRequest::new(Arc::clone(input), ToolEnvironmentContribution::new());
    let collected = session
        .events()
        .with_event_routing(EventRouting::Broadcast)
        .waterfall::<ToolEnvironmentEvent, _, _>(request, |_| async {
            Ok(ToolEnvironmentContribution::new())
        });
    let interrupted = interrupted(input, session.poll_interval());
    tokio::pin!(collected);
    let outcome = tokio::select! {
        biased;
        reason = interrupted => return Err(reason),
        collected = &mut collected => collected,
    };
    match outcome {
        Ok(contribution) => Ok(contribution),
        Err(error) if is_control_stop(&error) => Err(ToolRuntimeError::Cancelled),
        Err(_) => {
            agent_telemetry::event!(Warn, "tool_environment_contribution_rejected");
            tracing::warn!(
                target: "codeagent_tool_environment",
                "tool_environment_contribution_rejected"
            );
            Ok(ToolEnvironmentContribution::new())
        }
    }
}

/// Resolves when the call is cancelled or reaches its deadline, so a
/// contributor that never answers cannot hold the call.
async fn interrupted(input: &ToolPolicyInput, poll: Duration) -> ToolRuntimeError {
    let mut tick = tokio::time::interval(poll);
    let deadline = tokio::time::sleep_until(tokio::time::Instant::from_std(input.deadline()));
    tokio::pin!(deadline);
    loop {
        if input.cancellation().is_cancelled() {
            return ToolRuntimeError::Cancelled;
        }
        tokio::select! {
            biased;
            _ = &mut deadline => return ToolRuntimeError::Timeout,
            _ = tick.tick() => {}
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/environment.rs"]
mod tests;
