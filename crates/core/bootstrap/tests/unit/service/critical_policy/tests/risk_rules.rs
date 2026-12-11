//! 用真实 Cordis 依赖验证建议规则进入权威授权路径。

use super::*;
use crate::mock_runtime::agent_loop::{KernelTextGateway, TextOperation, TextToolCall};
use codeagent_plugin_authorization_and_approval::gateway::{
    CapabilityRequest, PolicyDecision, RiskLevel,
};
use codeagent_plugin_configuration_and_feature_flags::Profile;
use codeagent_plugin_security_checks::{
    PolicyRule, PolicyRules, PolicyRulesPlugin, RiskLevel as RuleRisk,
};
use core_contracts::CallContext;

fn request(capability: &str) -> CapabilityRequest {
    CapabilityRequest {
        request_id: "request".into(),
        subject_id: "owner".into(),
        session_id: "session".into(),
        turn_id: "turn".into(),
        plugin_id: "fixture.policy".into(),
        plugin_version: "1.0.0".into(),
        capability: capability.into(),
        action: "run".into(),
        parameter_digest: "digest".into(),
        permissions: BTreeSet::new(),
        risk: RiskLevel::Medium,
        policy_version: "policy-1".into(),
        now: 10,
    }
}

fn rule(capability: &str, limit: RuleRisk, denied: bool) -> PolicyRule {
    PolicyRule {
        capability: capability.into(),
        maximum_risk_without_approval: limit,
        denied,
    }
}

#[tokio::test]
#[ignore = "v1 持久 Turn 已删除；mock 不执行 Turn，原用例等待 V2 宿主接入"]
async fn trusted_service_startup_rule_blocks_builtin_artifact_approval_admission() {
    let directory = tempfile::tempdir().unwrap();
    let default_dir = directory.path().join("default");
    let restricted_dir = directory.path().join("restricted");
    for data_dir in [&default_dir, &restricted_dir] {
        codeagent_plugin_session_management::storage::create_private_managed_directory(data_dir)
            .unwrap();
    }
    let address = "127.0.0.1:0".parse().unwrap();
    let mut context = CallContext::new(
        "request".into(),
        "trace".into(),
        std::time::Instant::now() + Duration::from_secs(5),
        "owner".into(),
    );
    context.session_id = Some("session".into());
    context.turn_id = Some("turn".into());
    context.workspace_id = Some("workspace".into());
    let call = TextToolCall {
        call_id: "tool-call".into(),
        operation: TextOperation::SaveArtifact,
        text: "内容".into(),
    };

    // 文件写入工具由既有 Profile 显式启用，规则测试沿用相同工具配置。
    let mut profile = Profile::default();
    profile.runtime.artifact_tool_enabled = true;
    let default =
        crate::LocalService::open_with_profile(&default_dir, address, "local-token", &profile)
            .await
            .unwrap();
    assert!(
        default
            .artifact_gateway()
            .approval_capability(&call, &context)
            .is_some()
    );
    let restricted = crate::LocalService::open_with_policy_rules(
        &restricted_dir,
        address,
        "local-token",
        &profile,
        None,
        vec![rule("artifact", RuleRisk::Critical, true)],
    )
    .await
    .unwrap();
    assert!(
        restricted
            .artifact_gateway()
            .approval_capability(&call, &context)
            .is_none()
    );
}

#[tokio::test]
async fn trusted_rules_raise_approval_or_deny_and_retired_rules_cannot_reopen_access() {
    let mut runtime = BuiltinRuntime::new();
    runtime
        .mount_service::<_, codeagent_plugin_session_management::storage::SqliteStore>(
            codeagent_plugin_session_management::storage::SqliteStoragePlugin,
            codeagent_plugin_session_management::storage::SqliteStore::open_in_memory().unwrap(),
        )
        .await
        .unwrap();
    let mut state = ServerState::default();
    state
        .capability_gateway
        .lock()
        .unwrap()
        .register_permissions("fixture.policy", []);
    crate::service::critical_services::mount_execution_services(
        &mut runtime,
        &mut state,
        vec![
            rule("fixture.approve", RuleRisk::Low, false),
            rule("fixture.deny", RuleRisk::Critical, true),
        ],
    )
    .await
    .unwrap();
    let previous = runtime.service::<PolicyService>().unwrap();
    {
        let mut gateway = state.lock_policy().unwrap();
        assert!(matches!(
            gateway.evaluate(&request("fixture.approve")),
            Ok(PolicyDecision::RequireApproval { .. })
        ));
        assert!(matches!(
            gateway.evaluate(&request("fixture.deny")),
            Ok(PolicyDecision::Deny { .. })
        ));
        assert_eq!(
            gateway.evaluate(&request("fixture.other")),
            Ok(PolicyDecision::Allow)
        );
    }

    let rule_id = PluginId::from(PolicyRules::NAME);
    assert!(runtime.unmount(&rule_id).await.unwrap());
    assert!(previous.lock().is_none());
    assert!(state.lock_policy().is_none());

    // Cordis 可以重新满足依赖。新源中较松的规则仍不能撤销此进程已启用的限制。
    runtime
        .mount(
            rule_id,
            PolicyRulesPlugin,
            vec![rule("fixture.approve", RuleRisk::Critical, false)],
        )
        .await
        .unwrap();
    assert_eq!(
        runtime
            .settled_state(&PluginId::from(PolicyService::NAME))
            .await
            .unwrap(),
        Some(FiberState::Active)
    );
    let current = runtime.service::<PolicyService>().unwrap();
    state.bind_policy(current).unwrap();
    let mut gateway = state.lock_policy().unwrap();
    assert!(matches!(
        gateway.evaluate(&request("fixture.approve")),
        Ok(PolicyDecision::RequireApproval { .. })
    ));
    assert!(matches!(
        gateway.evaluate(&request("fixture.deny")),
        Ok(PolicyDecision::Deny { .. })
    ));
    assert!(previous.lock().is_none());
}
