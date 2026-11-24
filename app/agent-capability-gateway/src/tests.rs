use super::*;

fn request(risk: RiskLevel, now: u64) -> CapabilityRequest {
    CapabilityRequest {
        request_id: "req-1".into(),
        subject_id: "user-1".into(),
        session_id: "session-1".into(),
        turn_id: "turn-1".into(),
        plugin_id: "plugin.tool".into(),
        plugin_version: "1.0.0".into(),
        capability: "filesystem.write".into(),
        action: "write".into(),
        parameter_digest: "digest-1".into(),
        permissions: ["workspace.write".to_owned()].into_iter().collect(),
        risk,
        policy_version: "policy-1".into(),
        now,
    }
}

#[test]
fn low_risk_allow_and_missing_permission_deny() {
    let mut gateway = CapabilityGateway::default();
    gateway.register_permissions("plugin.tool", ["workspace.write".to_owned()]);
    assert_eq!(
        gateway.evaluate(&request(RiskLevel::Medium, 10)).unwrap(),
        PolicyDecision::Allow
    );
    let mut denied = request(RiskLevel::Low, 10);
    denied.permissions = ["network.open".to_owned()].into_iter().collect();
    assert!(matches!(
        gateway.evaluate(&denied).unwrap(),
        PolicyDecision::Deny { .. }
    ));
}

#[test]
fn high_risk_requires_bound_approval_then_allows() {
    let mut gateway = CapabilityGateway::default();
    gateway.register_permissions("plugin.tool", ["workspace.write".to_owned()]);
    let request = request(RiskLevel::High, 10);
    let PolicyDecision::RequireApproval {
        approval_id,
        expires_at,
    } = gateway.evaluate(&request).unwrap()
    else {
        panic!("high risk must require approval")
    };
    assert_eq!(expires_at, 310);
    assert_eq!(
        gateway.authorize(&approval_id, &request).unwrap(),
        PolicyDecision::RequireApproval {
            approval_id: approval_id.clone(),
            expires_at: 310,
        }
    );
    gateway
        .respond(&approval_id, &request, ApprovalResponse::Approved)
        .unwrap();
    assert_eq!(
        gateway.authorize(&approval_id, &request).unwrap(),
        PolicyDecision::Allow
    );
}

#[test]
fn approval_binding_change_is_rejected() {
    let mut gateway = CapabilityGateway::default();
    gateway.register_permissions("plugin.tool", ["workspace.write".to_owned()]);
    let original = request(RiskLevel::Critical, 10);
    let PolicyDecision::RequireApproval { approval_id, .. } = gateway.evaluate(&original).unwrap()
    else {
        panic!("critical risk must require approval")
    };
    let mut changed = original.clone();
    changed.parameter_digest = "different".into();
    assert_eq!(
        gateway.respond(&approval_id, &changed, ApprovalResponse::Approved),
        Err(GatewayError::ApprovalBindingMismatch)
    );
    let mut action_changed = original;
    action_changed.action = "delete".into();
    assert_eq!(
        gateway.respond(&approval_id, &action_changed, ApprovalResponse::Approved),
        Err(GatewayError::ApprovalBindingMismatch)
    );
}

#[test]
fn expired_approval_cannot_be_used() {
    let mut gateway = CapabilityGateway::default();
    gateway.register_permissions("plugin.tool", ["workspace.write".to_owned()]);
    let original = request(RiskLevel::High, 10);
    let PolicyDecision::RequireApproval { approval_id, .. } = gateway.evaluate(&original).unwrap()
    else {
        panic!("high risk must require approval")
    };
    let mut expired = original.clone();
    expired.now = 310;
    assert_eq!(
        gateway.respond(&approval_id, &expired, ApprovalResponse::Approved),
        Err(GatewayError::ApprovalExpired)
    );
}

fn pending_approval(gateway: &mut CapabilityGateway, request: &CapabilityRequest) -> String {
    let PolicyDecision::RequireApproval { approval_id, .. } = gateway.evaluate(request).unwrap()
    else {
        panic!("high risk must require approval")
    };
    approval_id
}

#[test]
fn rules_only_tighten_policy_and_preserve_the_original_approval_binding() {
    let mut gateway = CapabilityGateway::default();
    let medium = request(RiskLevel::Medium, 10);
    gateway.restrict_capability(
        &medium.capability,
        CapabilityRestriction::ApprovalAbove(RiskLevel::Low),
    );
    assert!(matches!(
        gateway.evaluate(&medium),
        Ok(PolicyDecision::Deny { .. })
    ));
    gateway.register_permissions(&medium.plugin_id, medium.permissions.clone());
    gateway.restrict_capability(
        &medium.capability,
        CapabilityRestriction::ApprovalAbove(RiskLevel::Critical),
    );
    let PolicyDecision::RequireApproval { approval_id, .. } = gateway
        .evaluate_with_approval_id(&medium, "bound-approval".into())
        .unwrap()
    else {
        panic!("规则应提高 Medium 调用的审批要求");
    };
    assert_eq!(approval_id, "bound-approval");
    gateway
        .respond(&approval_id, &medium, ApprovalResponse::Approved)
        .unwrap();
    assert_eq!(
        gateway.authorize(&approval_id, &medium),
        Ok(PolicyDecision::Allow)
    );

    let pending = pending_approval(&mut gateway, &medium);
    gateway.restrict_capability(&medium.capability, CapabilityRestriction::Deny);
    gateway.restrict_capability(
        &medium.capability,
        CapabilityRestriction::ApprovalAbove(RiskLevel::Critical),
    );
    assert!(matches!(
        gateway.evaluate(&medium),
        Ok(PolicyDecision::Deny { .. })
    ));
    assert!(matches!(
        gateway.authorize(&approval_id, &medium),
        Ok(PolicyDecision::Deny { .. })
    ));
    assert!(matches!(
        gateway.respond(&pending, &medium, ApprovalResponse::Approved),
        Err(GatewayError::PermissionDenied(_))
    ));
    assert!(!gateway.allows_approved_capability(
        &medium.plugin_id,
        &medium.capability,
        &medium.permissions
    ));
}

#[test]
fn a_permissive_rule_cannot_skip_default_high_risk_approval() {
    let mut gateway = CapabilityGateway::default();
    let high = request(RiskLevel::High, 10);
    gateway.register_permissions(&high.plugin_id, high.permissions.clone());
    gateway.restrict_capability(
        &high.capability,
        CapabilityRestriction::ApprovalAbove(RiskLevel::Critical),
    );
    assert!(matches!(
        gateway.evaluate(&high),
        Ok(PolicyDecision::RequireApproval { .. })
    ));
}

#[test]
fn approval_binds_the_exact_requested_permission_scope() {
    let mut gateway = CapabilityGateway::default();
    gateway.register_permissions(
        "plugin.tool",
        ["workspace.read".to_owned(), "workspace.write".to_owned()],
    );
    let original = request(RiskLevel::High, 10);
    let approval_id = pending_approval(&mut gateway, &original);

    let mut changed = original.clone();
    changed.permissions.insert("workspace.read".into());
    assert_eq!(
        gateway.respond(&approval_id, &changed, ApprovalResponse::Approved),
        Err(GatewayError::ApprovalBindingMismatch)
    );
    gateway
        .respond(&approval_id, &original, ApprovalResponse::Approved)
        .unwrap();
    changed.permissions.clear();
    assert_eq!(
        gateway.authorize(&approval_id, &changed),
        Err(GatewayError::ApprovalBindingMismatch)
    );
}

#[test]
fn permission_changes_invalidate_pending_and_approved_requests() {
    let mut gateway = CapabilityGateway::default();
    let original_permissions = || ["workspace.write".to_owned()];
    gateway.register_permissions("plugin.tool", original_permissions());
    let original = request(RiskLevel::High, 10);
    let approved = pending_approval(&mut gateway, &original);
    let pending = pending_approval(&mut gateway, &original);
    gateway
        .respond(&approved, &original, ApprovalResponse::Approved)
        .unwrap();

    gateway.register_permissions("plugin.tool", original_permissions());
    gateway.register_permissions("other.plugin", ["workspace.read".to_owned()]);
    assert_eq!(
        gateway.authorize(&approved, &original),
        Ok(PolicyDecision::Allow)
    );

    gateway.register_permissions("plugin.tool", []);
    assert!(matches!(
        gateway.authorize(&approved, &original),
        Err(GatewayError::PermissionDenied(_))
    ));
    assert!(matches!(
        gateway.respond(&pending, &original, ApprovalResponse::Approved),
        Err(GatewayError::PermissionDenied(_))
    ));

    gateway.register_permissions("plugin.tool", original_permissions());
    assert!(matches!(
        gateway.authorize(&approved, &original),
        Err(GatewayError::PermissionDenied(_))
    ));
    let new_approval = pending_approval(&mut gateway, &original);
    gateway.register_permissions(
        "plugin.tool",
        ["workspace.read".to_owned(), "workspace.write".to_owned()],
    );
    assert!(matches!(
        gateway.authorize(&new_approval, &original),
        Err(GatewayError::PermissionDenied(_))
    ));
}

#[test]
fn mismatched_request_cannot_change_approval_state() {
    let mut gateway = CapabilityGateway::default();
    gateway.register_permissions("plugin.tool", ["workspace.write".to_owned()]);
    let original = request(RiskLevel::High, 10);
    let approval_id = pending_approval(&mut gateway, &original);

    let mut mismatched = original.clone();
    mismatched.turn_id = "different-turn".into();
    mismatched.now = 310;
    assert_eq!(
        gateway.respond(&approval_id, &mismatched, ApprovalResponse::Denied),
        Err(GatewayError::ApprovalBindingMismatch)
    );
    gateway
        .respond(&approval_id, &original, ApprovalResponse::Approved)
        .unwrap();
    assert_eq!(
        gateway.authorize(&approval_id, &mismatched),
        Err(GatewayError::ApprovalBindingMismatch)
    );
    assert_eq!(
        gateway.authorize(&approval_id, &original),
        Ok(PolicyDecision::Allow)
    );
}
