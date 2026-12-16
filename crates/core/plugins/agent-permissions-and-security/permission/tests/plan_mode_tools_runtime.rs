//! 在真实的工具运行时上验证：权限插件启动时把进入和退出 plan 模式的两个工具登记到运行时，
//! 调用它们会切换调用方所在会话的权限模式。
pub mod support;
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_permission::{
    PermissionConfig,
    permission_evaluate::plan_mode_tools::{ENTER_PLAN_MODE, EXIT_PLAN_MODE},
};
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility, sdk::PropertyContextExt};
use core_contracts::{AgentId, CallContext, SessionId, ToolCallId};
use observability_service_contracts::OperationRecorder;
use serde_json::json;
use std::{
    collections::BTreeSet,
    num::NonZeroUsize,
    sync::Arc,
    time::{Duration, Instant},
};
use support::permission_evaluate::{mount_permission_with, open, session};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolCall, ToolCallContext, ToolGateway, ToolName, ToolOutcome,
    ToolPreparation, ToolRuntimeService,
};

fn limits() -> ToolRuntimeLimits {
    let n = |v| NonZeroUsize::new(v).unwrap();
    ToolRuntimeLimits {
        max_json_depth: n(32),
        cancellation_poll: Duration::from_millis(2),
        progress_interval: Duration::from_millis(20),
        governance_timeout: Some(Duration::from_secs(2)),
    }
}

fn recorder() -> OperationRecorder {
    let n = |v: usize| NonZeroUsize::new(v).unwrap();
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

/// 挂载真实的工具运行时，再挂载权限插件；授权范围由这里交给权限插件。
async fn mount() -> (Runtime, Arc<ToolRuntimeService>, Arc<ToolAuthority>) {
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
    let root = runtime.context();
    root.spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host).unwrap())
        .await
        .unwrap();
    let service = root
        .reflect()
        .get::<ToolRuntimeService>(ServiceVisibility::Published)
        .ok()
        .flatten()
        .unwrap();
    mount_permission_with(
        &root,
        PermissionConfig {
            tool_scope: Some(authority.root_scope()),
            ..Default::default()
        },
    )
    .await;
    open(&root, "acceptEdits").await;
    (runtime, service, authority)
}

/// 调用方是会话 s 的 alice，工作空间是 w；和权限插件里会话记录的作用域相同。
fn call_context(authority: &ToolAuthority) -> ToolCallContext {
    let caller = authority
        .caller(
            AgentId::from("agent".to_owned()),
            SessionId::from("s".to_owned()),
            Vec::new(),
        )
        .unwrap();
    let access =
        ToolAccessPolicy::new(caller, authority.root_scope(), None, BTreeSet::new()).unwrap();
    let mut request = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(10),
        "alice".into(),
    );
    request.session_id = Some(SessionId::from("s".to_owned()));
    request.workspace_id = Some("w".into());
    ToolCallContext::new(request, access).unwrap()
}

async fn invoke(service: &ToolRuntimeService, tool: &str, context: ToolCallContext) {
    let call = ToolCall {
        call_id: ToolCallId::from(format!("call-{tool}")),
        name: ToolName::new(tool).unwrap(),
        arguments: json!({}),
    };
    let prepared = match service.prepare(call, context).await.unwrap() {
        ToolPreparation::Ready(prepared) => prepared,
        ToolPreparation::Finished(result) => {
            panic!("{tool} finished early: {:?}", result.outcome())
        }
    };
    let result = service.invoke(prepared).await.unwrap();
    assert!(
        matches!(result.outcome(), Ok(ToolOutcome::Completed(_))),
        "{tool}: {:?}",
        result.outcome()
    );
}

async fn mode(root: &cordis_plugin_sdk::Context) -> String {
    use codeagent_plugin_permission::contracts::permission::ManageSessionPermissionMode;
    root.get::<codeagent_plugin_permission::contracts::services::permission::SessionPermissionModeService>()
        .unwrap()
        .call_async(|s, _| async move { s.get_session_permission_mode(session()).await })
        .await
        .unwrap()
        .unwrap()
        .binding
        .mode_id
}

/// SDV for the plan mode tools registered on the real tool runtime.
/// # Brief
/// The permission plugin registers EnterPlanMode and ExitPlanMode when the composition root passes the
/// runtime scope; calling them switches the calling session to plan mode and back to the previous mode.
#[tokio::test]
async fn sdv_plan_mode_tools_registered_on_tool_runtime() {
    let (runtime, service, authority) = mount().await;
    let root = runtime.context();
    let context = call_context(&authority);
    assert_eq!(mode(&root).await, "acceptEdits");

    invoke(&service, ENTER_PLAN_MODE, context.clone()).await;
    assert_eq!(mode(&root).await, "plan");

    invoke(&service, EXIT_PLAN_MODE, context.clone()).await;
    assert_eq!(mode(&root).await, "acceptEdits");
}
