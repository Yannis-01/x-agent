//! Only a fresh, exact tool Ask can be parked for a future process.
use crate::contracts::permission_approval::{ApprovalError, AskRequestView, CreateAskRequest};
use core_runtime_services::recovery::{ApprovalBridge, approval_bridge};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(super) struct Transfer {
    pub(super) bridge: ApprovalBridge,
    pub(super) remaining: Duration,
    expires_ms: u64,
}

impl Transfer {
    pub(super) fn for_request(request: &CreateAskRequest) -> Result<Option<Self>, ApprovalError> {
        let Some(bridge) = approval_bridge() else {
            return Ok(None);
        };
        if request.correlation.category != "tool.execute" {
            return Ok(None);
        }
        let Some(proof) = bridge.ask_proof() else {
            return if bridge.resume().is_some() {
                bridge.invalidate();
                Err(ApprovalError::Unavailable)
            } else {
                Ok(None)
            };
        };
        if proof["id"].as_str() != Some(request.correlation.operation_id.as_str())
            || proof["subject"].as_str() != Some(request.scope.subject.as_str())
            || proof["workspace"].as_str() != request.scope.workspace.as_deref()
            || proof["session"].as_str() != request.scope.session.as_deref()
        {
            if bridge.resume().is_some() {
                bridge.invalidate();
                return Err(ApprovalError::Unavailable);
            }
            return Ok(None);
        }
        let deadline = bridge.ask_deadline().ok_or(ApprovalError::Unavailable)?;
        let deadline = if bridge.resume().is_some() {
            deadline.min(bridge.resume_deadline().ok_or(ApprovalError::Unavailable)?)
        } else {
            deadline
        };
        let epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| ApprovalError::Unavailable)?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.as_millis() == 0 {
            return Err(ApprovalError::Unavailable);
        }
        let expires_ms = u64::try_from(epoch.saturating_add(remaining).as_millis())
            .map_err(|_| ApprovalError::Unavailable)?;
        Ok(Some(Self {
            bridge,
            remaining,
            expires_ms,
        }))
    }

    pub(super) fn arm(&self, view: &AskRequestView) -> bool {
        if self
            .bridge
            .resume()
            .is_some_and(|old| old["approval_id"].as_str() == Some(view.id.as_str()))
        {
            self.bridge.invalidate();
            return false;
        }
        let Some(tool) = self.bridge.ask_proof() else {
            return false;
        };
        self.bridge.arm(serde_json::json!({
            "tool": tool,
            "approval_id": view.id,
            "expires_ms": self.expires_ms.min(view.deadline_at),
        }))
    }
}
