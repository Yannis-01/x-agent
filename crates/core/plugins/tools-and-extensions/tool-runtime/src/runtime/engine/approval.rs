//! A portable Ask is a request to repeat authorization, never its outcome.
use super::{Call, ToolInfo, ToolPolicyInput, ToolRuntimeError};
use core_runtime_services::recovery::{
    ApprovalBridge, ApprovalStatus, approval_bridge, with_approval_bridge,
};
use serde_json::json;
use std::future::Future;

pub(super) struct Transfer(Option<ApprovalBridge>);

impl Transfer {
    pub(super) fn capture() -> Self {
        Self(approval_bridge())
    }

    pub(super) async fn run<F: Future>(self, operation: F) -> F::Output {
        with_approval_bridge(self.0.clone(), operation).await
    }
}

impl Drop for Transfer {
    fn drop(&mut self) {
        let Some(bridge) = &self.0 else { return };
        // The Ask future may have been dropped on cancellation or timeout.
        match bridge.status() {
            ApprovalStatus::Pending => {
                bridge.disarm();
            }
            ApprovalStatus::Initial if bridge.resume().is_some() => {
                agent_telemetry::event!(
                    Warn,
                    "restored tool left preparation before a fresh approval",
                );
                tracing::warn!(target: crate::LOG_TARGET, bound = bridge.ask_proof().is_some(), "restored tool left preparation before a fresh approval");
                bridge.invalidate();
            }
            _ => {}
        }
    }
}

pub(super) fn check_source(info: &ToolInfo) -> Result<(), ToolRuntimeError> {
    let Some(bridge) = approval_bridge() else {
        return Ok(());
    };
    if !info.required_capabilities.is_empty() && !bridge.external_hook() {
        return Err(ToolRuntimeError::InvalidPreparation);
    }
    if bridge.resume().is_some() && bridge.resume_deadline().is_none() {
        bridge.invalidate();
        return Err(ToolRuntimeError::Timeout);
    }
    Ok(())
}

pub(super) fn bind(
    call: &Call,
    input: &ToolPolicyInput,
    reasons: &[String],
) -> Result<(), ToolRuntimeError> {
    let Some(bridge) = approval_bridge() else {
        return Ok(());
    };
    let info = call
        .info
        .get()
        .ok_or(ToolRuntimeError::InvalidPreparation)?;
    if !bridge.can_reissue(
        info.source.as_str(),
        info.schema.name.as_str(),
        input.effective_arguments(),
    ) {
        return if bridge.external_hook() {
            Ok(())
        } else {
            Err(ToolRuntimeError::InvalidPreparation)
        };
    }
    // Registration numbers have process-local meaning. Bind stable semantics
    // and rerun all live policies and final guard admission in the new process.
    let proof = json!({
        "format": 1,
        "session": input.caller().session_id().as_str(),
        "subject": input.origin().subject_id().as_str(),
        "workspace": input.origin().workspace_id().map(|id| id.as_str()),
        "id": input.call().call_id.as_str(),
        "requested": input.call().name.as_str(),
        "original": input.call().arguments,
        "canonical": info.schema.name.as_str(),
        "schema": info.schema.input_schema,
        "source": info.source.as_str(),
        "description": info.schema.description,
        "arguments": input.effective_arguments(),
        "read_only": input.is_read_only(),
        "target": input.subject_path(),
        "reasons": reasons,
    });
    if let Some(old) = bridge.resume()
        && old["tool"] != proof
    {
        // Only local field names may appear in logs. Arguments, policy
        // reasons and session identifiers can contain private user data.
        let fields: Vec<_> = proof
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(key, value)| {
                (old["tool"].get(key) != Some(value)).then_some(key.as_str())
            })
            .collect();
        agent_telemetry::event!(Warn, "restored tool requires a different authorization");
        tracing::warn!(target: crate::LOG_TARGET, ?fields, "restored tool requires a different authorization");
    }
    if !bridge.bind_ask(proof, input.deadline()) && bridge.resume().is_some() {
        agent_telemetry::event!(
            Warn,
            "restored authorization could not bind to current tool"
        );
        tracing::warn!(target: crate::LOG_TARGET, "restored authorization could not bind to current tool");
        return Err(ToolRuntimeError::InvalidPreparation);
    }
    Ok(())
}

pub(super) fn require_fresh_permission() -> Result<(), ToolRuntimeError> {
    if let Some(bridge) = approval_bridge() {
        if bridge.status() == ApprovalStatus::Initial && bridge.resume().is_none() {
            return Ok(());
        }
        if !bridge.admitted() {
            if bridge.status() == ApprovalStatus::Initial {
                agent_telemetry::event!(Warn, "restored tool received no explicit approval");
                tracing::warn!(target: crate::LOG_TARGET, "restored tool received no explicit approval");
                bridge.invalidate();
            }
            return Err(ToolRuntimeError::InvalidPreparation);
        }
    }
    Ok(())
}
