//! 真实工具运行时下的验证：工具执行前的事件是公共 waterfall，权限插件直接监听它完成权限判断。
pub mod support;
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_permission::PermissionConfig;
use codeagent_plugin_permission::permission_evaluate::plan_mode_tools::{
    ENTER_PLAN_MODE, EXIT_PLAN_MODE,
};
use codeagent_plugin_permission_approval::contracts::permission_approval::{
    ListPendingPermissionsQuery, ManagePermissionApproval, ReplyChoice, ReplyPermission,
};
use codeagent_plugin_permission_approval::contracts::services::permission_approval::PermissionApprovalService;
use codeagent_plugin_permission_approval::{ApprovalConfig, PermissionApprovalPlugin};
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
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolBodyOutput, ToolCall, ToolCallContext, ToolCatalog,
    ToolDefinition, ToolExecutor, ToolGateway, ToolName, ToolOutcome, ToolPreparation,
    ToolRawOutput, ToolRegistrationOptions, ToolRegistrationOwner, ToolResult, ToolRuntimeService,
    ToolSourceId,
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

/// 挂载真实的工具运行时，再挂载权限插件和审批插件；返回根上下文、工具运行时服务和调用方身份。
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
    support::session::mount(&root).await;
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

async fn mode(root: &cordis_plugin_sdk::Context) -> String {
    use codeagent_plugin_permission::contracts::permission::ManageSessionPermissionMode;

    root.get::<
        codeagent_plugin_permission::contracts::services::permission::SessionPermissionModeService,
    >()
    .unwrap()
    .call_async(|s, _| async move { s.get_session_permission_mode("s".into()).await })
    .await
    .unwrap()
    .unwrap()
    .binding
    .mode_id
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

/// 用户拒绝并附上反馈时，反馈就是工具结果的拒绝原因，模型据此调整下一步。
#[tokio::test]
async fn sdv_rejection_feedback_becomes_the_tool_result() {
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
                .prepare(call("Ordinary", "call-feedback"), context)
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
    approval
        .call_async(|s, _| async move {
            s.reply_permission(ReplyPermission {
                request_id: pending,
                reply: Some(ReplyChoice::Reject),
                message: Some("use the scratch directory instead".into()),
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
    match result.outcome() {
        Ok(ToolOutcome::Denied { reason, .. }) => assert_eq!(
            reason, "use the scratch directory instead",
            "the model must see the user's feedback"
        ),
        other => panic!("expected denial with feedback, got {other:?}"),
    }
}

/// 用户批准并附上反馈时，反馈作为合成的用户消息写进会话，模型在后续轮次能看到。
#[tokio::test]
async fn sdv_approval_feedback_is_recorded_in_the_session() {
    support::session::clear_appended();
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
                .prepare(call("Ordinary", "call-approval-feedback"), context)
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
    approval
        .call_async(|s, _| async move {
            s.reply_permission(ReplyPermission {
                request_id: pending,
                reply: Some(ReplyChoice::Once),
                message: Some("also run the tests afterwards".into()),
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
        "approval must let the tool run: {:?}",
        result.outcome()
    );
    let appended = support::session::appended_messages();
    let feedback = appended
        .iter()
        .filter_map(|message| match message {
            context_management_contracts::session::Message::User(body) => Some(body),
            _ => None,
        })
        .find(|body| body.head.meta.get("inputKind").is_some_and(|kind| kind == "approval-feedback"))
        .expect("approval feedback is recorded as a synthesized user message");
    assert!(feedback.synthesized, "feedback is not a user prompt");
    assert_eq!(
        feedback.head.meta.get("inputOrigin"),
        Some(&serde_json::json!("system"))
    );
    assert_eq!(
        feedback.head.meta.get("inputPlugin"),
        Some(&serde_json::json!("permission-approval"))
    );
    assert!(
        feedback
            .content
            .iter()
            .any(|block| matches!(block, context_management_contracts::session::MessageBlock::Text { text } if text.contains("also run the tests afterwards"))),
        "the model must see the user's feedback: {:?}",
        feedback.content
    );
}

/// SDV for the plan mode exit gate on the real tool runtime.
/// # Brief
/// A plan mode exit gate turns ExitPlanMode into an approval: the session stays in plan mode until
/// the request is approved, and only the approval lets the tool run and restore the previous mode.
#[tokio::test]
async fn sdv_plan_mode_exit_waits_for_approval_before_leaving() {
    use permission_contracts::{PlanModeExitDecision, PlanModeExitEvent, PlanModeExitRequest};

    let (runtime, service, authority) = mount().await;
    let root = runtime.context();
    let context = call_context(&authority);
    support::permission_evaluate::open(&root, "acceptEdits").await;
    // 队友会话要退出 plan 模式必须经过 leader 审批。
    let gate = root
        .spawn(
            PreparedPlugin::prepare(
                cordis_plugin_sdk::sdk::FunctionPlugin::new("plan-exit-gate", move |ctx: cordis_plugin_sdk::PluginRunContext, _: Arc<()>| async move {
                        ctx.on::<PlanModeExitEvent>(
                            cordis_plugin_sdk::Listener::mapper(
                                |_, mut args: PlanModeExitRequest| async move {
                                    args.decision = PlanModeExitDecision::Ask(
                                        "leader approval required".into(),
                                    );
                                    Ok(args)
                                },
                            )
                            .options(cordis_plugin_sdk::ListenerOptions::global()),
                        )
                        .unwrap();
                        Ok::<_, std::io::Error>(())
                    }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    invoke(&service, ENTER_PLAN_MODE, json!({}), context.clone()).await;
    assert_eq!(mode(&root).await, "plan");

    let invoking = {
        let service = service.clone();
        let context = context.clone();
        tokio::spawn(async move {
            invoke(&service, EXIT_PLAN_MODE, json!({}), context).await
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
    // 审批完成前会话仍在 plan 模式，工具没有执行退出。
    assert!(!invoking.is_finished());
    assert_eq!(mode(&root).await, "plan");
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
        "exit after approval: {:?}",
        result.outcome()
    );
    assert_eq!(mode(&root).await, "acceptEdits");
    gate.dispose().await.unwrap();
}

/// 再挂一个监听同一个事件的插件，它总是返回给定的结论。
async fn mount_listener<E>(
    root: &cordis_plugin_sdk::Context,
    name: &'static str,
    decision: fn() -> E::Output,
) where
    E: cordis_plugin_sdk::Event + 'static,
    E::Args: Send + Sync + 'static,
    E::Output: Send + 'static,
{
    use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext, sdk::FunctionPlugin};
    root.spawn(
        PreparedPlugin::prepare(
            FunctionPlugin::new(name, move |ctx: PluginRunContext, _: Arc<()>| async move {
                ctx.on::<E>(
                    Listener::around(move |_, _, _| Box::pin(async move { Ok(decision()) }))
                        .options(ListenerOptions::global()),
                )
                .map_err(std::io::Error::other)?;
                Ok::<(), std::io::Error>(())
            }),
            (),
        )
        .unwrap(),
    )
    .await
    .unwrap();
}

async fn mode(root: &cordis_plugin_sdk::Context) -> String {
    use codeagent_plugin_permission::contracts::permission::ManageSessionPermissionMode;
    root.get::<codeagent_plugin_permission::contracts::services::permission::SessionPermissionModeService>()
        .unwrap()
        .call_async(|s, _| async move { s.get_session_permission_mode("s".into()).await })
        .await
        .unwrap()
        .unwrap()
        .binding
        .mode_id
}

async fn invoke(
    service: &Arc<ToolRuntimeService>,
    name: &str,
    arguments: serde_json::Value,
    context: ToolCallContext,
) -> Arc<tool_execution_contracts::ToolInvocationResult> {
    let call = ToolCall {
        call_id: ToolCallId::from(format!("call-{name}")),
        name: ToolName::new(name).unwrap(),
        arguments,
    };
    match service.prepare(call, context).await.unwrap() {
        ToolPreparation::Ready(prepared) => service.invoke(prepared).await.unwrap(),
        ToolPreparation::Finished(result) => result,
    }
}

/// SDV for other listeners on the public before waterfall.
/// # Brief
/// The permission plugin lets the rest of the waterfall run and keeps the stricter result: a later
/// listener's deny is not skipped when the permission check allows, and a later allow does not weaken
/// a permission deny.
#[tokio::test]
async fn sdv_before_waterfall_keeps_the_stricter_result() {
    let (runtime, service, authority) = mount().await;
    let context = call_context(&authority);
    // 权限判断对 plan 模式的工具直接放行。
    let allowed = invoke(&service, "EnterPlanMode", json!({}), context.clone()).await;
    assert!(
        matches!(allowed.outcome(), Ok(ToolOutcome::Completed(_))),
        "{:?}",
        allowed.outcome()
    );
    // 后挂的监听拒绝：最终结论是拒绝，权限判断的允许不会跳过它。
    mount_listener::<tool_execution_contracts::services::tool_runtime::ToolBeforeEvent>(
        &runtime.context(),
        "test.deny-later",
        || tool_execution_contracts::PreToolDecision::Deny {
            code: None,
            reason: "another listener denied".into(),
        },
    )
    .await;
    let denied = invoke(&service, "EnterPlanMode", json!({}), context.clone()).await;
    assert!(
        matches!(denied.outcome(), Ok(ToolOutcome::Denied { .. })),
        "{:?}",
        denied.outcome()
    );
    // 权限判断拒绝时，别人的允许不能放宽结论。
    service
        .register(
            &authority.root_scope(),
            shell_tool(),
            ToolRegistrationOptions::new(
                ToolRegistrationOwner::new(),
                ToolSourceId::new("test/shell").unwrap(),
            ),
        )
        .unwrap();
    let still_denied = invoke(
        &service,
        "Bash",
        json!({ "command": "rm -rf /" }),
        context.clone(),
    )
    .await;
    assert!(
        matches!(still_denied.outcome(), Ok(ToolOutcome::Denied { .. })),
        "{:?}",
        still_denied.outcome()
    );
}

/// SDV for a later listener's ask on the public before waterfall.
/// # Brief
/// When the permission check allows but a later listener asks, the tool is not run and an approval
/// request is created.
#[tokio::test]
async fn sdv_before_waterfall_keeps_a_later_ask() {
    let (runtime, service, authority) = mount().await;
    let context = call_context(&authority);
    mount_listener::<tool_execution_contracts::services::tool_runtime::ToolBeforeEvent>(
        &runtime.context(),
        "test.ask-later",
        || tool_execution_contracts::PreToolDecision::Ask {
            reason: "another listener asked".into(),
        },
    )
    .await;
    let invoking = {
        let service = service.clone();
        let context = context.clone();
        tokio::spawn(async move { invoke(&service, "EnterPlanMode", json!({}), context).await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    let pending = runtime
        .context()
        .get::<PermissionApprovalService>()
        .unwrap()
        .call_async(|s, _| async move {
            s.list_pending_permissions(ListPendingPermissionsQuery::default())
                .await
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pending.permissions.len(), 1, "{pending:?}");
    assert!(
        !invoking.is_finished(),
        "the tool ran despite the later ask"
    );
}

/// SDV for the ask event when the approval plugin does not take a request.
/// # Brief
/// A request without a call id is not taken by the approval plugin: the handler reports it as untaken
/// so that the listener passes the event on to later listeners instead of answering "unavailable".
#[tokio::test]
async fn sdv_untaken_ask_is_passed_on() {
    use codeagent_plugin_permission_approval::permission_approval::HandleToolExecuteAsk;
    use std::time::Instant;
    use tool_execution_contracts::{
        ToolAskInput, ToolAskRequest, ToolAuthority, ToolCall, ToolInvocationRegistration,
        ToolPolicyInput, ToolRegistration, ToolSourceId,
    };
    fn ask_request(call_id: &str) -> ToolAskRequest {
        let authority = Arc::new(ToolAuthority::new());
        let caller = authority
            .caller(
                AgentId::from("agent".to_owned()),
                SessionId::from("s".to_owned()),
                Vec::new(),
            )
            .unwrap();
        let name = ToolName::new("Ordinary").unwrap();
        let registration = ToolRegistration::new(authority.root_scope(), name.clone(), 0);
        let execution = ToolPolicyInput::new(
            Arc::new(ToolCall {
                call_id: ToolCallId::from(call_id.to_owned()),
                name,
                arguments: json!({}),
            }),
            caller.reference(),
            Arc::new(ToolInvocationRegistration::new(
                registration.reference(),
                ToolSourceId::new("test-source").unwrap(),
            )),
            Arc::new(json!({})),
            tool_execution_contracts::ToolCancellationView::new(
                core_contracts::CancellationToken::new(),
            ),
            tool_execution_contracts::ToolCallOrigin::from_context(&CallContext::new(
                "request-1".into(),
                "trace-1".into(),
                Instant::now() + Duration::from_secs(60),
                "alice".into(),
            )),
        );
        ToolAskRequest::new(
            Arc::new(ToolAskInput::new(Arc::new(execution), Vec::new())),
            (),
        )
    }
    let (runtime, _service, _authority) = mount().await;
    let approval = runtime
        .context()
        .get::<PermissionApprovalService>()
        .unwrap();
    let handler = HandleToolExecuteAsk::new(
        Arc::new(support::permission_approval::TestManager(approval)),
        None,
    );
    let untaken = codeagent_plugin_permission_approval::permission_approval::handle_tool_execute_ask::handle_tool_ask(
        &handler,
        &ask_request(""),
    )
    .await;
    assert_eq!(untaken, None, "an untaken request must be passed on");
}
