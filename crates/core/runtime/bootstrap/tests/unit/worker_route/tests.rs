//! 验证已签只读路线共享 Policy 的代际边界，同时保持原权限表。

use super::*;
use crate::service::builtin_runtime::BuiltinRuntime;
use crate::service::critical_policy::PolicyPlugin;
use codeagent_plugin_authorization_and_approval::gateway::CapabilityGateway;
use cordis_rs::Service;
use core_contracts::PluginId;
use std::{collections::BTreeSet, time::Instant};

#[tokio::test]
async fn retired_policy_cannot_authorize_a_fixed_or_pinned_read_only_route() {
    let mut runtime = BuiltinRuntime::new();
    let policy_id = PluginId::from(PolicyService::NAME);
    let permissions = BTreeSet::from(["workspace.write".to_owned()]);
    let mut gateway = CapabilityGateway::default();
    gateway.register_permissions("fixture.worker", permissions.clone());
    let gateway = Arc::new(Mutex::new(gateway));
    runtime
        .mount(policy_id.clone(), PolicyPlugin::default(), gateway.clone())
        .await
        .unwrap();
    let service = runtime.service::<PolicyService>().unwrap();
    let fixed = WorkerRoutePolicy::ReadOnly(Arc::downgrade(&service));
    let pinned = fixed.clone();

    let identity = TextProviderIdentity {
        plugin_id: "fixture.worker".into(),
        plugin_version: "1.2.0".into(),
        config_digest: [1; 32],
    };
    let mut ctx = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now(),
        "owner".into(),
    );
    ctx.plugin_id = Some("fixture.worker".into());
    ctx.plugin_version = Some("1.2.0".into());
    assert!(fixed.validate(&identity, &ctx).is_ok());
    assert!(pinned.validate(&identity, &ctx).is_ok());
    let mut different = ctx.clone();
    different.plugin_version = Some("2.0.0".into());
    assert_eq!(
        pinned.validate(&identity, &different),
        Err(ErrorCategory::PermissionDenied)
    );
    assert!(
        gateway
            .lock()
            .unwrap()
            .allows_permissions("fixture.worker", &permissions)
    );

    runtime.unmount(&policy_id).await.unwrap();
    assert_eq!(
        fixed.validate(&identity, &ctx),
        Err(ErrorCategory::Unavailable)
    );
    runtime
        .mount(policy_id, PolicyPlugin::default(), gateway)
        .await
        .unwrap();
    assert_eq!(
        pinned.validate(&identity, &ctx),
        Err(ErrorCategory::Unavailable)
    );
    assert!(
        WorkerRoutePolicy::IdentityOnly
            .validate(&identity, &ctx)
            .is_ok()
    );
    runtime.shutdown().await.unwrap();
}
