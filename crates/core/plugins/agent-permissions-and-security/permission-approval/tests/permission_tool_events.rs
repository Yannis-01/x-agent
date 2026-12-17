//! 工具运行时事件的端到端测试：权限插件处理 tool.execute.before，审批插件处理 tool.execute.ask。
pub mod support;
use codeagent_plugin_permission::contracts::permission::PermissionFuture;
use codeagent_plugin_permission::{
    PermissionConfig, PermissionEvaluatePlugin,
    permission_evaluate::config::{PermissionSettings, ReadPermissionSettings},
};
use codeagent_plugin_permission_approval::contracts::permission_approval::{
    AskState, ManagePermissionApproval, ReplyChoice,
};
use codeagent_plugin_permission_approval::{ApprovalConfig, PermissionApprovalPlugin};
use cordis_plugin_sdk::{Context, DispatchError, FiberHandle, PreparedPlugin};
use core_contracts::{
    AgentId, AgentIdentity, CallContext, CancellationToken, SessionId, ToolCallId,
};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use support::permission_approval::TestManager;
use support::permission_evaluate::runtime;
use tool_execution_contracts::services::tool_runtime::{
    ToolAskEvent, ToolAskRequest, ToolBeforeEvent, ToolBeforeRequest,
};
use tool_execution_contracts::{
    AskResolution, PreToolDecision, ToolAskInput, ToolAuthority, ToolCall, ToolCallOrigin,
    ToolCancellationView, ToolInvocationRegistration, ToolName, ToolPolicyInput, ToolRegistration,
    ToolSourceId,
};

/// 返回固定配置的读取入口。
struct FixedSettings(PermissionSettings);
impl ReadPermissionSettings for FixedSettings {
    fn read_permission_settings(
        &self,
        _: Option<&std::path::Path>,
    ) -> PermissionFuture<'_, PermissionSettings> {
        Box::pin(async move { Ok(self.0.clone()) })
    }
}

/// 按工具运行时的格式构造一次工具调用的资料：调用者是会话 s，主体是 alice。
fn policy_input(tool: &str, arguments: Value) -> Arc<ToolPolicyInput> {
    policy_input_with_id(tool, arguments, "call-1")
}

/// 同上，并指定调用 ID：不同次调用的 ID 不能相同。
fn policy_input_with_id(tool: &str, arguments: Value, call_id: &str) -> Arc<ToolPolicyInput> {
    build_policy_input(tool, arguments, call_id, None)
}

/// 构造一次携带代理继承树的调用资料；继承树由 Agent Runtime 在准备调用时写入。
fn policy_input_with_identity(
    tool: &str,
    arguments: Value,
    call_id: &str,
    identity: AgentIdentity,
) -> Arc<ToolPolicyInput> {
    build_policy_input(tool, arguments, call_id, Some(identity))
}

fn build_policy_input(
    tool: &str,
    arguments: Value,
    call_id: &str,
    identity: Option<AgentIdentity>,
) -> Arc<ToolPolicyInput> {
    let authority = ToolAuthority::new();
    let caller = authority
        .caller(
            AgentId::from("agent".to_owned()),
            SessionId::from("s".to_owned()),
            Vec::new(),
        )
        .unwrap();
    let name = ToolName::new(tool).unwrap();
    let registration = ToolRegistration::new(authority.root_scope(), name.clone(), 0);
    let invocation = ToolInvocationRegistration::new(
        registration.reference(),
        ToolSourceId::new("test-source").unwrap(),
    );
    let call = ToolCall {
        call_id: ToolCallId::from(call_id.to_owned()),
        name,
        arguments,
    };
    let mut context = CallContext::new(
        "request-1".into(),
        "trace-1".into(),
        Instant::now() + Duration::from_secs(60),
        "alice".into(),
    );
    context.identity = identity;
    Arc::new(ToolPolicyInput::new(
        Arc::new(call),
        caller.reference(),
        Arc::new(invocation),
        Arc::new(json!({})),
        ToolCancellationView::new(CancellationToken::new()),
        ToolCallOrigin::from_context(&context),
    ))
}

async fn mount_permission(root: &Context) -> FiberHandle {
    let config = PermissionConfig {
        settings_reader: Some(Arc::new(FixedSettings(PermissionSettings {
            allow_rules: vec!["allow-tool".into()],
            deny_rules: vec!["deny-tool".into()],
            ..PermissionSettings::default()
        }))),
        ..PermissionConfig::default()
    };
    root.spawn(PreparedPlugin::prepare(PermissionEvaluatePlugin, config).unwrap())
        .await
        .unwrap()
}

/// 像工具运行时那样发出执行前事件。
async fn before(
    root: &Context,
    input: Arc<ToolPolicyInput>,
) -> Result<PreToolDecision, DispatchError> {
    root.waterfall::<ToolBeforeEvent, _, _>(ToolBeforeRequest::new(input, ()), |_| async {
        Ok(PreToolDecision::Allow)
    })
    .await
}

/// SDV for tool.execute.before handled by the permission plugin.
/// # Brief
/// A tool call is decided by the permission evaluation: an allow rule yields Allow, a deny rule yields
/// Deny with the reason, and a call without a rule yields Ask so the tool runtime asks the user.
#[tokio::test]
async fn sdv_tool_before_event_is_decided_by_permissions() {
    let rt = runtime();
    let root = rt.context();
    let permission = mount_permission(&root).await;

    let allowed = before(
        &root,
        policy_input("allow-tool", json!({ "path": "/work/project/a.txt" })),
    )
    .await
    .unwrap();
    assert_eq!(allowed, PreToolDecision::Allow);

    let denied = before(&root, policy_input("deny-tool", json!({})))
        .await
        .unwrap();
    assert!(matches!(denied, PreToolDecision::Deny { .. }), "{denied:?}");

    let asked = before(&root, policy_input("other-tool", json!({})))
        .await
        .unwrap();
    assert!(matches!(asked, PreToolDecision::Ask { .. }), "{asked:?}");

    permission.dispose().await.unwrap();
}

/// SDV for tool.execute.ask handled by the approval plugin.
/// # Brief
/// When the tool runtime asks the user, the approval plugin creates a pending request and waits;
/// approving the request resolves the ask as Allow and rejecting it resolves as Rejected.
#[tokio::test]
async fn sdv_tool_ask_event_waits_for_user_reply() {
    let rt = runtime();
    let root = rt.context();
    support::session::mount(&root).await;
    let approval = root
        .spawn(
            PreparedPlugin::prepare(PermissionApprovalPlugin, ApprovalConfig::default()).unwrap(),
        )
        .await
        .unwrap();
    let m = TestManager(
        root.get::<codeagent_plugin_permission_approval::contracts::services::permission_approval::PermissionApprovalService>()
            .unwrap(),
    );

    let ask = |tool: &'static str, call_id: &'static str| {
        let root = root.clone();
        async move {
            let input = policy_input_with_id(tool, json!({ "command": "ls" }), call_id);
            let request = ToolAskRequest::new(
                Arc::new(ToolAskInput::new(
                    input,
                    vec!["规则没有匹配，需要确认".into()],
                )),
                (),
            );
            root.waterfall::<ToolAskEvent, _, _>(request, |_| async {
                Ok(AskResolution::Unavailable)
            })
            .await
        }
    };

    // 询问发出后出现一条待审批请求；批准后询问结果为允许。
    let waiting = tokio::spawn(ask("Bash", "call-1"));
    let id = wait_for_pending(&m).await;
    m.reply_permission_approval(support::permission_approval::reply(
        &id,
        "r1",
        ReplyChoice::Once,
    ))
    .await
    .unwrap();
    assert_eq!(waiting.await.unwrap().unwrap(), AskResolution::Allow);
    let stored = m.get_permission_ask(id).await.unwrap();
    assert_eq!(stored.state, AskState::Approved);
    assert_eq!(stored.presentation.details["tool"], json!("Bash"));

    // 拒绝后询问结果为拒绝，并带上原因。
    let waiting = tokio::spawn(ask("Write", "call-2"));
    let id = wait_for_pending(&m).await;
    m.reply_permission_approval(support::permission_approval::reply(
        &id,
        "r2",
        ReplyChoice::Reject,
    ))
    .await
    .unwrap();
    assert!(matches!(
        waiting.await.unwrap().unwrap(),
        AskResolution::Rejected { .. }
    ));

    approval.dispose().await.unwrap();
}

/// SDV for the inheritance tree travelling with the tool ask.
/// # Brief
/// Agent Runtime writes the tree into the tool call context, the tool runtime keeps it on the ask
/// input, and the approval plugin freezes it into the request so `permission.asked` can route a
/// subagent's ask to the root session.
#[tokio::test]
async fn sdv_tool_ask_carries_the_agent_identity() {
    use core_contracts::AgentIdentity;

    let rt = runtime();
    let root = rt.context();
    support::session::mount(&root).await;
    let approval = root
        .spawn(
            PreparedPlugin::prepare(PermissionApprovalPlugin, ApprovalConfig::default()).unwrap(),
        )
        .await
        .unwrap();
    let m = TestManager(
        root.get::<codeagent_plugin_permission_approval::contracts::services::permission_approval::PermissionApprovalService>()
            .unwrap(),
    );
    let identity = AgentIdentity {
        agent_id: "worker".into(),
        main_agent_id: "lead".into(),
        main_session_id: "s".into(),
        session_id: "worker".into(),
        parent_agent_id: Some("lead".into()),
        parent_session_id: Some("s".into()),
        ..AgentIdentity::default()
    };
    let ask_root = root.clone();
    let ask_identity = identity.clone();
    let waiting = tokio::spawn(async move {
        let input = policy_input_with_identity(
            "Bash",
            json!({ "command": "ls" }),
            "call-tree",
            ask_identity,
        );
        let request = ToolAskRequest::new(
            Arc::new(ToolAskInput::new(
                input,
                vec!["规则没有匹配，需要确认".into()],
            )),
            (),
        );
        ask_root
            .waterfall::<ToolAskEvent, _, _>(request, |_| async { Ok(AskResolution::Unavailable) })
            .await
    });

    let id = wait_for_pending(&m).await;
    let stored = m.get_permission_ask(id.clone()).await.unwrap();
    assert_eq!(stored.identity, Some(identity));
    m.reply_permission_approval(support::permission_approval::reply(
        &id,
        "r-tree",
        ReplyChoice::Reject,
    ))
    .await
    .unwrap();
    assert!(matches!(
        waiting.await.unwrap().unwrap(),
        AskResolution::Rejected { .. }
    ));

    approval.dispose().await.unwrap();
}

/// 等到出现一条待审批请求并返回它的 ID。
async fn wait_for_pending(m: &TestManager) -> String {
    for _ in 0..100 {
        let listed = m
            .list_pending_permissions(
                codeagent_plugin_permission_approval::contracts::permission_approval::ListPendingPermissionsQuery::default(),
            )
            .await
            .unwrap();
        if let Some(view) = listed.permissions.first() {
            return view.id.clone();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no pending approval request appeared");
}
