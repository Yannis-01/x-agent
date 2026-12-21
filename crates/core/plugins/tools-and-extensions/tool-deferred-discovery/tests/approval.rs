//! `ExecuteTool` forwards a deferred tool that needs approval.
//!
//! A real tool runtime, the permission and approval plugins and this plugin's
//! two tools are mounted together, and nothing on the path is replaced. The
//! call forwarded to the target must ask for approval on its own: it used to
//! reuse the id of the outer `ExecuteTool` call, and the approval plugin took
//! that second request for a conflicting repeat of the first one, so the target
//! never ran.

#[path = "support/fixture.rs"]
mod fixture;

use codeagent_plugin_configuration_and_feature_flags::SettingsPlugin;
use codeagent_plugin_environment_management::EnvironmentManagementPlugin;
use codeagent_plugin_permission::{PermissionConfig, PermissionEvaluatePlugin};
use codeagent_plugin_permission_approval::contracts::permission_approval::{
    ListPendingPermissionsQuery, ManagePermissionApproval, PendingPermission, PendingPermissions,
    ReplyChoice, ReplyPermission,
};
use codeagent_plugin_permission_approval::contracts::services::permission_approval::PermissionApprovalService;
use codeagent_plugin_permission_approval::{ApprovalConfig, PermissionApprovalPlugin};
use codeagent_plugin_tool_deferred_discovery::{DeferredToolsConfig, DeferredToolsPlugin};
use codeagent_plugin_tool_runtime::{
    ToolPresentation, ToolRuntimeHost, ToolRuntimeProviderPlugin, ToolSessionDiscoveryService,
};
use cordis_plugin_sdk::{
    Context, PreparedPlugin, Runtime, ServiceVisibility, sdk::PropertyContextExt,
};
use core_contracts::{AgentId, CallContext, SessionId, ToolCallId};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::task::JoinHandle;
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolBodyOutput, ToolCall, ToolCallContext, ToolDefinition,
    ToolEffect, ToolExecution, ToolExecutionMode, ToolExecutor, ToolGateway, ToolInvocationResult,
    ToolName, ToolOutcome, ToolPreparation, ToolRawOutput, ToolRegistrationOptions,
    ToolRegistrationOwner, ToolResult, ToolRuntimeService, ToolSourceId,
};

const TARGET: &str = "EchoTool";
const OUTER_CALL_ID: &str = "call-outer";

struct Chain {
    // Keeps the runtime alive for as long as the chain is used.
    _runtime: Runtime,
    root: Context,
    authority: Arc<ToolAuthority>,
    service: Arc<ToolRuntimeService>,
    target_calls: Arc<Mutex<Vec<String>>>,
    _home: tempfile::TempDir,
}

impl Chain {
    async fn mount() -> Self {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().to_path_buf();
        let authority = Arc::new(ToolAuthority::new());
        let host = Arc::new(
            ToolRuntimeHost::new(
                Arc::clone(&authority),
                fixture::limits(),
                tokio::runtime::Handle::current(),
                fixture::recorder(),
            )
            .unwrap(),
        );
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let root = runtime.context();
        root.plugin(
            EnvironmentManagementPlugin,
            EnvironmentManagementPlugin::process_config(),
        )
        .await
        .unwrap();
        root.spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host).unwrap())
            .await
            .unwrap();
        let service = root
            .reflect()
            .get::<ToolRuntimeService>(ServiceVisibility::Published)
            .ok()
            .flatten()
            .unwrap();
        let discovery = root
            .reflect()
            .get::<ToolSessionDiscoveryService>(ServiceVisibility::Published)
            .ok()
            .flatten()
            .unwrap();

        // The same user settings the approval plugin's own chain tests use: no
        // rule allows anything, so every call asks in the default mode.
        let user_dir = home.path().join("user");
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::write(user_dir.join("settings.json"), r#"{"permissions":{}}"#).unwrap();
        root.spawn(
            PreparedPlugin::prepare(
                SettingsPlugin,
                Some(
                    codeagent_plugin_configuration_and_feature_flags::settings::SettingsPaths {
                        home_dir: home.path().to_path_buf(),
                        user_dir,
                        additional_dir: None,
                    },
                ),
            )
            .unwrap(),
        )
        .await
        .unwrap();
        root.spawn(
            PreparedPlugin::prepare(
                PermissionEvaluatePlugin,
                PermissionConfig {
                    tool_scope: Some(authority.root_scope()),
                    default_working_directory: Some(directory),
                    ..PermissionConfig::default()
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
        root.spawn(
            PreparedPlugin::prepare(PermissionApprovalPlugin, ApprovalConfig::default()).unwrap(),
        )
        .await
        .unwrap();
        root.spawn(
            PreparedPlugin::prepare(
                DeferredToolsPlugin,
                DeferredToolsConfig::from_authority(&authority),
            )
            .unwrap(),
        )
        .await
        .unwrap();

        let target_calls = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&target_calls);
        let executor: ToolExecutor = Arc::new(move |execution: ToolExecution| {
            let seen = Arc::clone(&seen);
            Box::pin(async move {
                seen.lock()
                    .unwrap()
                    .push(execution.prepared().call().call_id.as_str().to_owned());
                Ok(ToolBodyOutput::Produced(ToolRawOutput::new(
                    serde_json::json!({ "echo": execution.prepared().effective_arguments() }),
                )))
            })
        });
        discovery
            .register(
                &authority.root_scope(),
                ToolDefinition::new(
                    ToolName::new(TARGET).unwrap(),
                    "Echo the text back",
                    serde_json::json!({"type":"object","properties":{"text":{"type":"string"}}}),
                    Vec::new(),
                    Some(Arc::new(|_| Ok(ToolExecutionMode::Parallel))),
                    executor,
                    Arc::new(|raw: &ToolRawOutput| {
                        Ok(ToolResult {
                            content: raw.value().to_string(),
                            structured: Some(raw.value().clone()),
                            truncated: false,
                            is_error: false,
                        })
                    }),
                )
                .unwrap()
                .with_effect(ToolEffect::ReadOnly),
                ToolRegistrationOptions::new(
                    ToolRegistrationOwner::new(),
                    ToolSourceId::new("test/deferred").unwrap(),
                ),
                ToolPresentation {
                    search_hint: Some("repeat text".to_owned()),
                    defer_loading: true,
                },
            )
            .unwrap();

        Self {
            _runtime: runtime,
            root,
            authority,
            service,
            target_calls,
            _home: home,
        }
    }

    fn context(&self) -> ToolCallContext {
        let caller = self
            .authority
            .caller(
                AgentId::from("agent".to_owned()),
                SessionId::from("s".to_owned()),
                Vec::new(),
            )
            .unwrap();
        let access =
            ToolAccessPolicy::new(caller, self.authority.root_scope(), None, BTreeSet::new())
                .unwrap();
        let mut request = CallContext::new(
            "request".into(),
            "trace".into(),
            Instant::now() + Duration::from_secs(60),
            "alice".into(),
        );
        request.session_id = Some(SessionId::from("s".to_owned()));
        request.workspace_id = Some("w".into());
        ToolCallContext::new(request, access).unwrap()
    }

    /// Start one call; it stays unfinished while it waits for the user.
    fn start(
        &self,
        tool: &str,
        call_id: &str,
        arguments: serde_json::Value,
    ) -> JoinHandle<Arc<ToolInvocationResult>> {
        let call = ToolCall {
            call_id: ToolCallId::from(call_id.to_owned()),
            name: ToolName::new(tool).unwrap(),
            arguments,
        };
        let service = Arc::clone(&self.service);
        let context = self.context();
        tokio::spawn(async move {
            match service.prepare(call, context).await.unwrap() {
                ToolPreparation::Ready(prepared) => service.invoke(prepared).await.unwrap(),
                ToolPreparation::Finished(result) => result,
            }
        })
    }

    /// Wait for the next pending approval request.
    async fn wait_pending(&self) -> PendingPermission {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let pending = self.list_pending().await;
                if let Some(first) = pending.permissions.first() {
                    return first.clone();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the call should create a pending approval request")
    }

    async fn list_pending(&self) -> PendingPermissions {
        self.root
            .get::<PermissionApprovalService>()
            .unwrap()
            .call_async(|service, _| async move {
                service
                    .list_pending_permissions(ListPendingPermissionsQuery::default())
                    .await
            })
            .await
            .unwrap()
            .unwrap()
    }

    /// Approve one request, as the user replying "once".
    async fn approve(&self, request: &PendingPermission) {
        self.root
            .get::<PermissionApprovalService>()
            .unwrap()
            .call_async(|service, _| async move {
                service
                    .reply_permission(ReplyPermission {
                        request_id: request.id.clone(),
                        reply: Some(ReplyChoice::Once),
                        message: None,
                    })
                    .await
            })
            .await
            .unwrap()
            .unwrap();
    }

    /// Approve the pending request for `tool` and return the finished call.
    async fn approve_and_finish(
        &self,
        call: JoinHandle<Arc<ToolInvocationResult>>,
        tool: &str,
    ) -> tool_execution_contracts::ToolResult {
        let pending = self.wait_pending().await;
        assert_eq!(
            pending.permission.as_ref().and_then(|value| value.as_str()),
            Some(tool),
            "the pending request is for {tool}"
        );
        self.approve(&pending).await;
        let result = tokio::time::timeout(Duration::from_secs(5), call)
            .await
            .expect("the call finishes once approved")
            .unwrap();
        match result.outcome() {
            Ok(ToolOutcome::Completed(output)) => output.clone(),
            Ok(ToolOutcome::Denied { reason, .. }) => {
                panic!("{tool} was denied: {reason}")
            }
            // 延迟工具在审批链之外被拦下：调用点没走发现的工具时才会出现，属测试内的错误路径。
            Ok(ToolOutcome::Deferred { .. }) => {
                panic!("{tool} was deferred instead of executed")
            }
            Err(error) => panic!("{tool} failed outside the permission chain: {error:?}"),
        }
    }
}

fn structured(result: &tool_execution_contracts::ToolResult) -> serde_json::Value {
    result.structured.clone().unwrap_or(serde_json::Value::Null)
}

/// # Brief
/// A deferred tool that needs approval runs through `ExecuteTool`: the outer
/// call and the forwarded call are approved separately, and the forwarded call
/// carries its own id.
#[tokio::test]
async fn execute_tool_runs_a_target_that_needs_approval() {
    let chain = Chain::mount().await;

    // ToolSearch 只检索工具索引，不访问文件，不是文件操作：不经过审批直接完成。
    let search = chain.start(
        "ToolSearch",
        "call-search",
        serde_json::json!({ "query": TARGET }),
    );
    let found = tokio::time::timeout(Duration::from_secs(5), search)
        .await
        .expect("ToolSearch finishes without approval")
        .unwrap();
    let found = match found.outcome() {
        Ok(ToolOutcome::Completed(output)) => output.clone(),
        other => panic!("ToolSearch did not complete: {other:?}"),
    };
    assert!(
        chain.list_pending().await.permissions.is_empty(),
        "ToolSearch creates no approval request"
    );
    assert_eq!(structured(&found)["matches"], serde_json::json!([TARGET]));

    let execute = chain.start(
        "ExecuteTool",
        OUTER_CALL_ID,
        serde_json::json!({ "tool_name": TARGET, "params": { "text": "hi" } }),
    );
    // The outer call asks first.
    let outer = chain.wait_pending().await;
    assert_eq!(
        outer.permission.as_ref().and_then(|value| value.as_str()),
        Some("ExecuteTool")
    );
    assert_eq!(outer.call_id.as_deref(), Some(OUTER_CALL_ID));
    chain.approve(&outer).await;

    // The forwarded call asks on its own, under an id of its own.
    let forwarded = chain.wait_pending().await;
    assert_eq!(
        forwarded
            .permission
            .as_ref()
            .and_then(|value| value.as_str()),
        Some(TARGET),
        "the target tool has its own approval request"
    );
    assert_eq!(
        forwarded.call_id.as_deref(),
        Some("call-outer->EchoTool"),
        "the forwarded call does not reuse the id of the outer call"
    );
    chain.approve(&forwarded).await;

    let result = tokio::time::timeout(Duration::from_secs(5), execute)
        .await
        .expect("ExecuteTool finishes once the target is approved")
        .unwrap();
    let output = match result.outcome() {
        Ok(ToolOutcome::Completed(output)) => output.clone(),
        other => panic!("ExecuteTool did not complete: {other:?}"),
    };
    assert_eq!(structured(&output)["tool_name"], TARGET);
    assert_eq!(structured(&output)["result"]["echo"]["text"], "hi");
    assert_eq!(
        *chain.target_calls.lock().unwrap(),
        vec!["call-outer->EchoTool"]
    );
    assert!(
        chain.list_pending().await.permissions.is_empty(),
        "no approval request is left pending"
    );
    drop(chain);
}
