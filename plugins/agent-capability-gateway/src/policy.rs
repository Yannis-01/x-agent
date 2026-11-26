//! Capability Gateway 的权限、风险和审批决策实现。

use super::models::*;
use std::collections::{BTreeMap, BTreeSet};

const RULE_DENIAL_REASON: &str = "capability is blocked by a trusted policy rule";

#[derive(Debug, Default)]
pub struct CapabilityGateway {
    source: agent_service_contracts::GatewaySourceId,
    permissions: BTreeMap<String, BTreeSet<String>>,
    restrictions: BTreeMap<String, CapabilityRestriction>,
    approvals: BTreeMap<String, ApprovalRecord>,
    next_approval: u64,
}

impl Clone for CapabilityGateway {
    fn clone(&self) -> Self {
        Self {
            source: Default::default(),
            permissions: self.permissions.clone(),
            restrictions: self.restrictions.clone(),
            approvals: self.approvals.clone(),
            next_approval: self.next_approval,
        }
    }
}

impl CapabilityGateway {
    /// 生命周期内只做收紧。重新装配或失去规则服务时，既有限制不得回退。
    pub fn restrict_capability(&mut self, capability: &str, restriction: CapabilityRestriction) {
        self.restrictions
            .entry(capability.to_owned())
            .and_modify(|existing| *existing = existing.stricter(restriction))
            .or_insert(restriction);
    }

    /// 持久层仍需核对审批绑定。此处复核当前权限和规则的拒绝约束。
    pub fn allows_approved_capability(
        &self,
        plugin_id: &str,
        capability: &str,
        permissions: &BTreeSet<String>,
    ) -> bool {
        self.allows_permissions(plugin_id, permissions) && !self.denies_capability(capability)
    }

    fn denies_capability(&self, capability: &str) -> bool {
        self.restrictions.get(capability) == Some(&CapabilityRestriction::Deny)
    }

    /// 运行时复核当前插件权限，审批仅授权已声明且仍然启用的能力。
    pub fn allows_permissions(&self, plugin_id: &str, permissions: &BTreeSet<String>) -> bool {
        self.permissions
            .get(plugin_id)
            .is_some_and(|allowed| permissions.is_subset(allowed))
    }

    pub fn register_permissions(
        &mut self,
        plugin_id: impl Into<String>,
        permissions: impl IntoIterator<Item = String>,
    ) {
        let plugin_id = plugin_id.into();
        let permissions = permissions.into_iter().collect();
        if self.permissions.get(&plugin_id) == Some(&permissions) {
            return;
        }
        // 权限集变更后，旧审批持续失效，重新授予权限也不能恢复旧审批。
        for approval in self.approvals.values_mut().filter(|approval| {
            approval.plugin_id == plugin_id
                && matches!(
                    approval.state,
                    ApprovalState::Pending | ApprovalState::Approved
                )
        }) {
            approval.state = ApprovalState::Invalidated;
        }
        self.permissions.insert(plugin_id, permissions);
    }

    pub fn evaluate(
        &mut self,
        request: &CapabilityRequest,
    ) -> Result<PolicyDecision, GatewayError> {
        self.evaluate_with_id_factory(request, |gateway| {
            gateway.next_approval += 1;
            format!("approval-{}", gateway.next_approval)
        })
    }

    /// 持久入口提供跨进程唯一的标识，避免旧回执与新审批相互混淆。
    pub fn evaluate_with_approval_id(
        &mut self,
        request: &CapabilityRequest,
        approval_id: String,
    ) -> Result<PolicyDecision, GatewayError> {
        self.evaluate_with_id_factory(request, |_| approval_id)
    }

    fn evaluate_with_id_factory(
        &mut self,
        request: &CapabilityRequest,
        approval_id: impl FnOnce(&mut Self) -> String,
    ) -> Result<PolicyDecision, GatewayError> {
        request.validate()?;
        let allowed = self.allows_permissions(&request.plugin_id, &request.permissions);
        if !allowed {
            return Ok(PolicyDecision::Deny {
                reason: "declared permission is not allowlisted".to_owned(),
            });
        }
        if self.denies_capability(&request.capability) {
            return Ok(rule_denial());
        }
        let requires_more = matches!(
            self.restrictions.get(&request.capability),
            Some(CapabilityRestriction::ApprovalAbove(limit)) if request.risk > *limit
        );
        if request.risk < RiskLevel::High && !requires_more {
            return Ok(PolicyDecision::Allow);
        }
        let approval_id = approval_id(self);
        if self.approvals.contains_key(&approval_id) {
            return Err(GatewayError::ApprovalAlreadyResolved);
        }
        let expires_at = request.now.saturating_add(300);
        self.approvals.insert(
            approval_id.clone(),
            ApprovalRecord {
                subject_id: request.subject_id.clone(),
                session_id: request.session_id.clone(),
                turn_id: request.turn_id.clone(),
                plugin_id: request.plugin_id.clone(),
                plugin_version: request.plugin_version.clone(),
                capability: request.capability.clone(),
                action: request.action.clone(),
                parameter_digest: request.parameter_digest.clone(),
                permissions: request.permissions.clone(),
                risk: request.risk,
                policy_version: request.policy_version.clone(),
                expires_at,
                state: ApprovalState::Pending,
            },
        );
        Ok(PolicyDecision::RequireApproval {
            approval_id,
            expires_at,
        })
    }

    /// 持久请求尚未发布时，撤回只存在于当前进程的候选记录。
    pub fn discard_pending_approval(&mut self, approval_id: &str) {
        if self
            .approvals
            .get(approval_id)
            .is_some_and(|entry| entry.state == ApprovalState::Pending)
        {
            self.approvals.remove(approval_id);
        }
    }

    pub fn respond(
        &mut self,
        approval_id: &str,
        request: &CapabilityRequest,
        response: ApprovalResponse,
    ) -> Result<(), GatewayError> {
        let denied = self.denies_capability(&request.capability);
        let approval = self.bound_approval(approval_id, request)?;
        if approval.state != ApprovalState::Pending {
            return Err(GatewayError::ApprovalAlreadyResolved);
        }
        if denied && response == ApprovalResponse::Approved {
            return Err(GatewayError::PermissionDenied(RULE_DENIAL_REASON.into()));
        }
        approval.state = match response {
            ApprovalResponse::Approved => ApprovalState::Approved,
            ApprovalResponse::Denied => ApprovalState::Denied,
        };
        Ok(())
    }

    pub fn authorize(
        &mut self,
        approval_id: &str,
        request: &CapabilityRequest,
    ) -> Result<PolicyDecision, GatewayError> {
        let denied = self.denies_capability(&request.capability);
        let approval = self.bound_approval(approval_id, request)?;
        if denied {
            return Ok(rule_denial());
        }
        match approval.state {
            ApprovalState::Approved => Ok(PolicyDecision::Allow),
            ApprovalState::Pending => Ok(PolicyDecision::RequireApproval {
                approval_id: approval_id.to_owned(),
                expires_at: approval.expires_at,
            }),
            ApprovalState::Denied => Ok(PolicyDecision::Deny {
                reason: "approval denied".to_owned(),
            }),
            ApprovalState::Expired => Err(GatewayError::ApprovalExpired),
            ApprovalState::Invalidated => Err(permission_scope_changed()),
        }
    }

    fn bound_approval(
        &mut self,
        approval_id: &str,
        request: &CapabilityRequest,
    ) -> Result<&mut ApprovalRecord, GatewayError> {
        request.validate()?;
        let approval = self
            .approvals
            .get_mut(approval_id)
            .ok_or_else(|| GatewayError::ApprovalNotFound(approval_id.to_owned()))?;
        // 校验通过后才能使用此次请求的时间推进审批状态。
        if !same_binding(approval, request) {
            return Err(GatewayError::ApprovalBindingMismatch);
        }
        if approval.state == ApprovalState::Invalidated {
            return Err(permission_scope_changed());
        }
        if approval.state == ApprovalState::Expired || request.now >= approval.expires_at {
            approval.state = ApprovalState::Expired;
            return Err(GatewayError::ApprovalExpired);
        }
        Ok(approval)
    }
}

fn rule_denial() -> PolicyDecision {
    PolicyDecision::Deny {
        reason: RULE_DENIAL_REASON.into(),
    }
}

fn permission_scope_changed() -> GatewayError {
    GatewayError::PermissionDenied("plugin permission scope changed after approval request".into())
}

fn same_binding(approval: &ApprovalRecord, request: &CapabilityRequest) -> bool {
    approval.subject_id == request.subject_id
        && approval.session_id == request.session_id
        && approval.turn_id == request.turn_id
        && approval.plugin_id == request.plugin_id
        && approval.plugin_version == request.plugin_version
        && approval.capability == request.capability
        && approval.action == request.action
        && approval.parameter_digest == request.parameter_digest
        && approval.permissions == request.permissions
        && approval.risk == request.risk
        && approval.policy_version == request.policy_version
}

impl agent_service_contracts::GatewaySource for CapabilityGateway {
    fn gateway_source(&self) -> Option<agent_service_contracts::GatewaySourceId> {
        Some(self.source.clone())
    }
}

impl agent_service_contracts::GatewayAccess for CapabilityGateway {
    fn restrict_capability(&mut self, capability: &str, restriction: CapabilityRestriction) {
        CapabilityGateway::restrict_capability(self, capability, restriction)
    }
    fn allows_approved_capability(
        &self,
        plugin_id: &str,
        capability: &str,
        permissions: &BTreeSet<String>,
    ) -> bool {
        CapabilityGateway::allows_approved_capability(self, plugin_id, capability, permissions)
    }
    fn allows_permissions(&self, plugin_id: &str, permissions: &BTreeSet<String>) -> bool {
        CapabilityGateway::allows_permissions(self, plugin_id, permissions)
    }
    fn register_permissions(&mut self, plugin_id: String, permissions: BTreeSet<String>) {
        CapabilityGateway::register_permissions(self, plugin_id, permissions)
    }
    fn evaluate(&mut self, request: &CapabilityRequest) -> Result<PolicyDecision, GatewayError> {
        CapabilityGateway::evaluate(self, request)
    }
    fn evaluate_with_approval_id(
        &mut self,
        request: &CapabilityRequest,
        approval_id: String,
    ) -> Result<PolicyDecision, GatewayError> {
        CapabilityGateway::evaluate_with_approval_id(self, request, approval_id)
    }
    fn discard_pending_approval(&mut self, approval_id: &str) {
        CapabilityGateway::discard_pending_approval(self, approval_id)
    }
    fn respond(
        &mut self,
        approval_id: &str,
        request: &CapabilityRequest,
        response: ApprovalResponse,
    ) -> Result<(), GatewayError> {
        CapabilityGateway::respond(self, approval_id, request, response)
    }
    fn authorize(
        &mut self,
        approval_id: &str,
        request: &CapabilityRequest,
    ) -> Result<PolicyDecision, GatewayError> {
        CapabilityGateway::authorize(self, approval_id, request)
    }
}
