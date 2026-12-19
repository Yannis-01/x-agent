use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_session_management::codeagent::session_worktree::SessionWorktree;
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use codeagent_plugin_tool_worktree::{
    Factory, WorktreeToolConfig, WorktreeToolPlugin, WorktreeToolService,
};
use context_management_contracts::session::service::SessionWorktreeService;
use cordis_plugin_sdk::{
    FiberHandle, PreparedPlugin, Runtime, ServiceVisibility, sdk::PropertyContextExt,
};
use core_contracts::{AgentId, SessionId};
use std::{collections::BTreeSet, num::NonZeroUsize, sync::Arc, time::Duration};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolCatalog, ToolName, ToolRegistrationOptions,
    ToolRegistrationOwner, ToolRuntimeService, ToolSourceId,
};

fn recorder() -> observability_service_contracts::OperationRecorder {
    let n = |v| NonZeroUsize::new(v).unwrap();
    OperationRecordsHost::new(OperationRecordLimits {
        max_operations: n(256),
        max_active: n(128),
        max_marks: n(32),
        max_query: n(256),
        max_storage_bytes: n(4 * 1024 * 1024),
    })
    .unwrap()
    .recorder()
}

fn limits() -> ToolRuntimeLimits {
    let n = |v| NonZeroUsize::new(v).unwrap();
    ToolRuntimeLimits {
        max_json_depth: n(32),
        cancellation_poll: Duration::from_millis(2),
        progress_interval: Duration::from_millis(20),
        governance_timeout: Some(Duration::from_secs(2)),
    }
}

async fn mount_dependencies() -> (Runtime, Arc<ToolAuthority>, FiberHandle, FiberHandle) {
    let authority = Arc::new(ToolAuthority::new());
    let host = Arc::new(
        ToolRuntimeHost::new(
            Arc::clone(&authority),
            limits(),
            tokio::runtime::Handle::current(),
            recorder(),
        )
        .unwrap(),
    );
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let tr_handle = ctx
        .spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host).unwrap())
        .await
        .unwrap();
    let sw_handle = ctx.plugin(SessionWorktree, None).await.unwrap();
    (runtime, authority, tr_handle, sw_handle)
}

#[tokio::test]
async fn tool_worktree_registers_enter_and_exit_tools_and_unregisters_on_retire() {
    let (runtime, authority, tr_handle, sw_handle) = mount_dependencies().await;
    let ctx = runtime.context();

    let tr_svc = ctx
        .reflect()
        .get::<ToolRuntimeService>(ServiceVisibility::Published)
        .unwrap()
        .expect("ToolRuntimeService published");

    let scope = authority.root_scope();
    let activation = Factory
        .activate(
            &ctx,
            WorktreeToolPlugin,
            WorktreeToolConfig {
                tool_scope: Some(scope),
            },
        )
        .await
        .unwrap();

    let svc = ctx
        .get::<WorktreeToolService>()
        .unwrap()
        .call(|s, _| s.registered_tools().to_vec())
        .unwrap();
    assert_eq!(svc, vec!["EnterWorktree", "ExitWorktree"]);

    let caller = authority
        .caller(
            AgentId::from("agent".to_owned()),
            SessionId::from("test-session".to_owned()),
            Vec::new(),
        )
        .unwrap();
    let access =
        ToolAccessPolicy::new(caller, authority.root_scope(), None, BTreeSet::new()).unwrap();
    assert!(
        tr_svc
            .lookup(&ToolName::new("EnterWorktree").unwrap(), &access)
            .unwrap()
            .is_some()
    );
    assert!(
        tr_svc
            .lookup(&ToolName::new("ExitWorktree").unwrap(), &access)
            .unwrap()
            .is_some()
    );

    activation.deactivate().await.unwrap();
    assert!(
        tr_svc
            .lookup(&ToolName::new("EnterWorktree").unwrap(), &access)
            .unwrap()
            .is_none()
    );
    assert!(
        tr_svc
            .lookup(&ToolName::new("ExitWorktree").unwrap(), &access)
            .unwrap()
            .is_none()
    );

    sw_handle.dispose().await.unwrap();
    tr_handle.dispose().await.unwrap();
}

#[tokio::test]
async fn conflicting_exit_registration_rolls_back_only_the_new_enter_tool() {
    let (runtime, authority, tr_handle, sw_handle) = mount_dependencies().await;
    let ctx = runtime.context();
    let catalog = ctx
        .reflect()
        .get::<ToolRuntimeService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let scope = authority.root_scope();
    let tools = WorktreeToolService::new(ctx.get::<SessionWorktreeService>().unwrap());
    let existing = catalog
        .register(
            &scope,
            tools.tools().exit_definition().unwrap(),
            ToolRegistrationOptions::new(
                ToolRegistrationOwner::new(),
                ToolSourceId::new("test/other-worktree").unwrap(),
            ),
        )
        .unwrap();
    let config = || WorktreeToolConfig {
        tool_scope: Some(scope.clone()),
    };
    assert!(
        Factory
            .activate(&ctx, WorktreeToolPlugin, config())
            .await
            .is_err()
    );
    assert!(
        catalog.unregister(&existing).unwrap(),
        "the old ExitWorktree must survive"
    );
    let activation = Factory
        .activate(&ctx, WorktreeToolPlugin, config())
        .await
        .expect("a leaked EnterWorktree would prevent reactivation");
    activation.deactivate().await.unwrap();
    sw_handle.dispose().await.unwrap();
    tr_handle.dispose().await.unwrap();
}
