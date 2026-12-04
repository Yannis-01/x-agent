//! 真实工具运行时下的验证：工具执行前的事件是公共 waterfall，权限插件直接监听它完成权限判断。
pub mod support;
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_permission::PermissionConfig;
use codeagent_plugin_permission_approval::contracts::permission_approval::{
    ListPendingPermissionsQuery, ManagePermissionApproval, ReplyChoice, ReplyPermission,
};
use codeagent_plugin_permission_approval::contracts::services::permission_approval::PermissionApprovalService;
use codeagent_plugin_permission_approval::{ApprovalConfig, PermissionApprovalPlugin};
use codeagent_plugin_tool_execution::{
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
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolBodyOutput, ToolCall, ToolCallContext, ToolCatalog,
    ToolDefinition, ToolExecutor, ToolGateway, ToolName, ToolOutcome, ToolPreparation,
    ToolRawOutput, ToolRegistrationOptions, ToolRegistrationOwner, ToolResult, ToolRuntimeService,
    ToolSourceId,
};

fn limits() -> ToolRuntimeLimits {
    let n = |v: usize| NonZeroUsize::new(v).unwrap();
    ToolRuntimeLimits {
        max_active: n(8),
        max_notification_tasks: n(4),
        max_registrations: n(64),
        max_before_policies: n(32),
        max_guards: n(32),
        max_ask_handlers: n(32),
        max_execution_extensions: n(32),
        max_execution_tasks: n(64),
        max_input_rewriters: n(32),
        max_after_policies: n(32),
        max_after_value_bytes: n(4194304),
        max_context_entries: n(16),
        max_context_bytes: n(4096),
        governance_timeout: Duration::from_secs(2),
        max_progress_channels: n(8),
        max_progress_channel_bytes: n(64),
        max_progress_delta_bytes: n(1024),
        max_progress_tail_bytes: n(4096),
        max_progress_tail_entries: n(8),
        progress_interval: Duration::from_millis(20),
        max_error_bytes: n(128),
        max_schema_bytes: n(4096),
        max_schema_cache_entries: n(32),
        max_schema_cache_bytes: n(262_144),
        max_input_bytes: n(4096),
        max_json_depth: n(32),
        cancellation_poll: Duration::from_millis(2),
        retirement_timeout: Duration::from_millis(100),
        notification_timeout: Duration::from_millis(30),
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

/// 挂载真实的工具运行时，再挂载权限插件和审批插件；返回根上下文、工具运行时服务和调用方身份。
async fn mount() -> (Runtime, Arc<ToolRuntimeService>, ToolAuthority) {
    let authority = ToolAuthority::new();
    let host = Arc::new(
        ToolRuntimeHost::new(
            authority.verifier(),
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
    // 装配方把工具运行时的授权范围交给权限插件，用于登记 plan 模式的工具。
    support::permission_evaluate::mount_permission_with(
        &root,
        PermissionConfig {
            tool_scope: Some(authority.root_scope()),
            ..Default::default()
        },
    )
    .await;
    root.spawn(
        PreparedPlugin::prepare(PermissionApprovalPlugin, ApprovalConfig::default()).unwrap(),
    )
    .await
    .unwrap();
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

fn call(tool: &str, id: &str) -> ToolCall {
    ToolCall {
        call_id: ToolCallId::from(id.to_owned()),
        name: ToolName::new(tool).unwrap(),
        arguments: json!({}),
    }
}

/// 一个没有声明目标路径的可写工具，用来触发询问。
fn ordinary_tool() -> ToolDefinition {
    let executor: ToolExecutor = Arc::new(|_execution| {
        Box::pin(async move {
            Ok(ToolBodyOutput::Produced(ToolRawOutput::new(
                json!({"echo": true}),
            )))
        })
    });
    ToolDefinition::new(
        ToolName::new("Ordinary").unwrap(),
        "An ordinary tool without an allow rule",
        json!({"type": "object"}),
        Vec::new(),
        None,
        executor,
        Arc::new(|raw: &ToolRawOutput| {
            Ok(ToolResult {
                content: raw.value().to_string(),
                structured: Some(raw.value().clone()),
                is_error: false,
                truncated: false,
            })
        }),
    )
    .unwrap()
}

/// SDV for the permission check on the public before waterfall.
/// # Brief
/// The permission plugin only listens to the public tool.execute.before event: a tool with an allow rule
/// runs without an approval request, and a built-in deny rule stops the tool without creating one.
#[tokio::test]
async fn sdv_permission_check_on_public_before_waterfall() {
    let (runtime, service, authority) = mount().await;
    let root = runtime.context();
    let context = call_context(&authority);
    let options = || {
        ToolRegistrationOptions::new(
            ToolRegistrationOwner::new(),
            ToolSourceId::new("test/ordinary").unwrap(),
        )
    };
    service
        .register(&authority.root_scope(), ordinary_tool(), options())
        .unwrap();
    service
        .register(&authority.root_scope(), shell_tool(), options())
        .unwrap();

    // 没有允许规则时，权限插件的判断是询问；询问事件的处理器还没有接通，这里只验证拒绝和允许。
    // 给这个工具加一条会话级的允许规则。
    let rules = root
        .get::<codeagent_plugin_permission::contracts::services::permission_rules::RuleManagementService>()
        .unwrap();
    let scope = support::permission_evaluate::scope();
    let read_scope = scope.clone();
    let revision = rules
        .call_async(|s, _| async move {
            use codeagent_plugin_permission::contracts::permission_rules::RuleManagement;
            s.get_permission_rules(read_scope)
                .await
                .map(|view| view.revision)
        })
        .await
        .unwrap()
        .unwrap();
    rules
        .call_async(move |s, _| async move {
            use codeagent_plugin_permission::contracts::permission_rules::{RuleChange, RuleManagement, RuleSpec};
            use codeagent_plugin_permission::contracts::permission::DecisionVote;
            s.update_permission_rules(
                scope,
                revision,
                vec![RuleChange::Add(RuleSpec {
                    id: "Session/Ordinary".into(),
                    matcher_id: "tool_name_equals".into(),
                    behavior: DecisionVote::Allow,
                    parameters: json!({"name": "Ordinary"}),
                    source: codeagent_plugin_permission::contracts::permission_rules::PermissionRuleSource::Session,
                })],
            )
            .await
        })
        .await
        .unwrap()
        .unwrap();

    // 有允许规则：直接执行完成，不产生待审批请求。
    let prepared = match service
        .prepare(call("Ordinary", "call-allowed"), context.clone())
        .await
        .unwrap()
    {
        ToolPreparation::Ready(prepared) => prepared,
        ToolPreparation::Finished(result) => panic!("finished early: {:?}", result.outcome()),
    };
    let result = service.invoke(prepared).await.unwrap();
    assert!(
        matches!(result.outcome(), Ok(ToolOutcome::Completed(_))),
        "{:?}",
        result.outcome()
    );

    // 内置拒绝规则命中：工具不会执行，也不会产生待审批请求。
    let denied = ToolCall {
        call_id: ToolCallId::from("call-denied".to_owned()),
        name: ToolName::new("Bash").unwrap(),
        arguments: json!({"command": "rm -rf /"}),
    };
    let result = match service.prepare(denied, context.clone()).await.unwrap() {
        ToolPreparation::Ready(prepared) => service.invoke(prepared).await.unwrap(),
        ToolPreparation::Finished(result) => result,
    };
    assert!(
        matches!(result.outcome(), Ok(ToolOutcome::Denied { .. })),
        "{:?}",
        result.outcome()
    );
    let pending = root
        .get::<PermissionApprovalService>()
        .unwrap()
        .call_async(|s, _| async move {
            s.list_pending_permissions(ListPendingPermissionsQuery::default())
                .await
        })
        .await
        .unwrap()
        .unwrap();
    assert!(pending.permissions.is_empty(), "{pending:?}");
}

/// 一个执行命令的工具，用来验证内置拒绝规则。
fn shell_tool() -> ToolDefinition {
    let executor: ToolExecutor = Arc::new(|_execution| {
        Box::pin(async move { Ok(ToolBodyOutput::Produced(ToolRawOutput::new(json!({})))) })
    });
    ToolDefinition::new(
        ToolName::new("Bash").unwrap(),
        "A shell tool",
        json!({"type": "object"}),
        Vec::new(),
        None,
        executor,
        Arc::new(|raw: &ToolRawOutput| {
            Ok(ToolResult {
                content: raw.value().to_string(),
                structured: Some(raw.value().clone()),
                is_error: false,
                truncated: false,
            })
        }),
    )
    .unwrap()
}

/// SDV for the ask flow on the public ask waterfall.
/// # Brief
/// A tool without an allow rule is asked about: the approval plugin only listens to the public
/// tool.execute.ask event, creates a pending request, and the tool runs after a Once reply and not before.
#[tokio::test]
async fn sdv_ask_flow_on_public_ask_waterfall() {
    let (runtime, service, authority) = mount().await;
    let root = runtime.context();
    let context = call_context(&authority);
    support::permission_evaluate::open(&root, "default").await;
    service
        .register(
            &authority.root_scope(),
            ordinary_tool(),
            ToolRegistrationOptions::new(
                ToolRegistrationOwner::new(),
                ToolSourceId::new("test/ordinary").unwrap(),
            ),
        )
        .unwrap();
    let invoking = {
        let service = service.clone();
        let context = context.clone();
        tokio::spawn(async move {
            let prepared = match service
                .prepare(call("Ordinary", "call-ordinary"), context)
                .await
                .unwrap()
            {
                ToolPreparation::Ready(prepared) => prepared,
                ToolPreparation::Finished(result) => {
                    panic!("finished early: {:?}", result.outcome())
                }
            };
            service.invoke(prepared).await.unwrap()
        })
    };
    let approval = root.get::<PermissionApprovalService>().unwrap();
    let pending = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let pending = approval
                .call_async(|s, _| async move {
                    s.list_pending_permissions(ListPendingPermissionsQuery::default())
                        .await
                })
                .await
                .unwrap()
                .unwrap();
            if let Some(first) = pending.permissions.first() {
                return first.id.clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(!invoking.is_finished(), "the tool ran before the reply");
    approval
        .call_async(|s, _| async move {
            s.reply_permission(ReplyPermission {
                request_id: pending,
                reply: Some(ReplyChoice::Once),
                message: None,
            })
            .await
        })
        .await
        .unwrap()
        .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), invoking)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(result.outcome(), Ok(ToolOutcome::Completed(_))),
        "after reply: {:?}",
        result.outcome()
    );
}
