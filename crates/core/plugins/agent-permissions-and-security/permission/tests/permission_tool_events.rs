//! 工具执行前事件的处理：是否只读和目标路径取自工具注册信息；plan 模式的两个工具不需要审批。
pub mod support;
use codeagent_plugin_permission::permission_evaluate::handle_tool_execute_before::{
    handle_tool_execute_before, tool_call_from_policy,
};
use codeagent_plugin_permission::{
    ENTER_PLAN_MODE, EXIT_PLAN_MODE, PlanModeTools, is_plan_mode_tool,
};
use core_contracts::{AgentId, CallContext, CancellationToken, SessionId, ToolCallId};
use permission_contracts::ManagePermissionExemptTools;
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tool_execution_contracts::PreToolDecision;
use tool_execution_contracts::{
    ToolAuthority, ToolCall, ToolCallOrigin, ToolCancellationView, ToolEffect,
    ToolInvocationRegistration, ToolName, ToolPolicyInput, ToolRegistration, ToolSourceId,
};

/// 按工具运行时的格式构造一次调用的资料；`effect` 和 `subject_path` 是工具注册时声明的两项信息。
fn policy_input(
    tool: &str,
    arguments: Value,
    effect: ToolEffect,
    subject_path: Option<&str>,
) -> Arc<ToolPolicyInput> {
    policy_input_from(tool, arguments, effect, subject_path, "test-source")
}

/// 与 [policy_input] 相同，但可以指定工具注册来源；豁免登记按来源匹配。
fn policy_input_from(
    tool: &str,
    arguments: Value,
    effect: ToolEffect,
    subject_path: Option<&str>,
    source: &str,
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
        ToolSourceId::new(source).unwrap(),
    )
    .with_subject(effect, subject_path.map(str::to_owned));
    let call = ToolCall {
        call_id: ToolCallId::from("call-1".to_owned()),
        name,
        arguments,
    };
    let context = CallContext::new(
        "request-1".into(),
        "trace-1".into(),
        Instant::now() + Duration::from_secs(60),
        "alice".into(),
    );
    Arc::new(ToolPolicyInput::new(
        Arc::new(call),
        caller.reference(),
        Arc::new(invocation),
        Arc::new(json!({})),
        ToolCancellationView::new(CancellationToken::new()),
        ToolCallOrigin::from_context(&context),
    ))
}

/// SDV for trusted registration metadata in the permission request.
/// # Brief
/// A read-only tool with a subject path yields isReadOnly true and that path; a mutating tool without a
/// subject yields false and no path, even when the model input claims otherwise.
#[test]
fn sdv_tool_event_reads_effect_and_subject_path_from_registration() {
    let read_only = policy_input(
        "Read",
        json!({"file_path": "/work/project/readme.txt"}),
        ToolEffect::ReadOnly,
        Some("/work/project/readme.txt"),
    );
    let request = tool_call_from_policy(&read_only);
    assert_eq!(request.input["isReadOnly"], json!(true));
    assert_eq!(
        request.input["resolvedFilePath"],
        json!("/work/project/readme.txt")
    );
    assert_eq!(request.tool_name, "Read");
    assert_eq!(request.scope.subject, "alice");
    assert_eq!(request.scope.session, "s");

    // 模型输入里的同名字段不能代替工具注册时的声明。
    let mutating = policy_input(
        "Read",
        json!({"isReadOnly": true, "resolvedFilePath": "/etc/passwd"}),
        ToolEffect::Mutating,
        None,
    );
    let request = tool_call_from_policy(&mutating);
    assert_eq!(request.input["isReadOnly"], json!(false));
    assert!(
        request.input.get("resolvedFilePath").is_none(),
        "{request:?}"
    );
}

/// SDV for the plan mode tools and their exemption from approval.
/// # Brief
/// EnterPlanMode and ExitPlanMode are allowed without a permission check while another tool without an
/// allow rule is asked about; entering plan mode switches the session and leaving restores the previous mode.
#[tokio::test]
async fn sdv_plan_mode_tools_switch_mode_without_approval() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let plugin = support::permission_evaluate::mount_permission(&root, vec![]).await;
    support::permission_evaluate::open(&root, "acceptEdits").await;
    let evaluator = support::permission_evaluate::evaluator(&root);

    // 普通工具没有允许规则时会询问；plan 模式的两个工具直接允许，不进入权限判断。
    let ordinary = policy_input("Read", json!({}), ToolEffect::Mutating, None);
    assert!(matches!(
        handle_tool_execute_before(&evaluator, &ordinary)
            .await
            .unwrap(),
        PreToolDecision::Ask { .. }
    ));
    for name in [ENTER_PLAN_MODE, EXIT_PLAN_MODE] {
        assert!(is_plan_mode_tool(name));
        let plan_tool = policy_input(name, json!({}), ToolEffect::Mutating, None);
        assert_eq!(
            handle_tool_execute_before(&evaluator, &plan_tool)
                .await
                .unwrap(),
            PreToolDecision::Allow
        );
    }
    assert!(!is_plan_mode_tool("Read"));

    // 进入 plan 模式后，退出时恢复进入前的模式。
    let tools = PlanModeTools::new(support::permission_evaluate::session_modes(&root));
    let session = support::permission_evaluate::session();
    assert_eq!(tools.enter(session.clone()).await.unwrap(), "plan");
    assert_eq!(tools.exit(session.clone()).await.unwrap(), "acceptEdits");
    // 不在 plan 模式时退出，保持当前模式不变。
    assert_eq!(tools.exit(session.clone()).await.unwrap(), "acceptEdits");

    // 两个工具的定义可以生成，名字正确，并且没有入参。
    let definitions = tools.definitions().unwrap();
    let names: Vec<_> = definitions
        .iter()
        .map(|definition| definition.name.as_str().to_owned())
        .collect();
    assert_eq!(names, ["EnterPlanMode", "ExitPlanMode"]);
    for definition in &definitions {
        assert_eq!(definition.input_schema["type"], json!("object"));
    }
    plugin.dispose().await.unwrap();
}

/// SDV for the plan mode exit gate.
/// # Brief
/// Without a plan mode exit listener, leaving plan mode is allowed. A listener can turn the decision
/// into Ask, which the tool runtime turns into an approval.
#[tokio::test]
async fn sdv_plan_mode_exit_gate_asks_when_a_listener_requires_approval() {
    use permission_contracts::{PlanModeExitDecision, PlanModeExitEvent, PlanModeExitRequest};

    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let plugin = support::permission_evaluate::mount_permission(&root, vec![]).await;
    let evaluator = support::permission_evaluate::evaluator(&root);
    let exit_tool = policy_input(EXIT_PLAN_MODE, json!({}), ToolEffect::Mutating, None);

    // 没有监听器时直接允许退出 plan 模式。
    assert_eq!(
        handle_tool_execute_before(&evaluator, &exit_tool)
            .await
            .unwrap(),
        PreToolDecision::Allow
    );

    // 监听器把退出改成需要确认：工具运行时据此发起询问，批准后才执行退出。
    let gate = root
        .spawn(
            cordis_plugin_sdk::PreparedPlugin::prepare(
                cordis_plugin_sdk::sdk::FunctionPlugin::new("plan-exit-gate", |ctx: cordis_plugin_sdk::PluginRunContext, _: Arc<()>| async move {
                    ctx.on::<PlanModeExitEvent>(
                        cordis_plugin_sdk::Listener::mapper(|_, mut args: PlanModeExitRequest| async move {
                            args.decision = PlanModeExitDecision::Ask("leader approval required".into());
                            Ok(args)
                        })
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
    assert_eq!(
        handle_tool_execute_before(&evaluator, &exit_tool)
            .await
            .unwrap(),
        PreToolDecision::Ask {
            reason: "leader approval required".into()
        }
    );

    gate.dispose().await.unwrap();
    plugin.dispose().await.unwrap();
}

/// 没有目标路径的只读工具（如 ToolSearch）不访问任何文件，不是文件操作：
/// default 模式下不需要审批，直接允许；没有声明只读的调用仍然进入询问。
#[tokio::test]
async fn sdv_read_only_tool_without_a_path_is_allowed() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let plugin = support::permission_evaluate::mount_permission(&root, vec![]).await;
    support::permission_evaluate::open(&root, "default").await;
    let evaluator = support::permission_evaluate::evaluator(&root);

    let search = policy_input("ToolSearch", json!({ "query": "read" }), ToolEffect::ReadOnly, None);
    assert_eq!(
        handle_tool_execute_before(&evaluator, &search).await.unwrap(),
        PreToolDecision::Allow
    );

    // 只读标记来自工具注册信息，模型输入里的同名字段不能代替。
    let spoofed = policy_input(
        "AnyTool",
        json!({ "isReadOnly": true }),
        ToolEffect::Mutating,
        None,
    );
    assert!(matches!(
        handle_tool_execute_before(&evaluator, &spoofed).await.unwrap(),
        PreToolDecision::Ask { .. }
    ));

    plugin.dispose().await.unwrap();
}

/// 工具插件向豁免登记表登记后，执行前不再进入权限判断；未登记的工具照常判断。
#[tokio::test]
async fn sdv_registered_exempt_tool_is_not_gated_by_permission() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let plugin = support::permission_evaluate::mount_permission(&root, vec![]).await;
    support::permission_evaluate::open(&root, "default").await;
    let evaluator = support::permission_evaluate::evaluator(&root);

    // 登记前：按普通工具进入权限判断。问答工具声明为只读且没有目标路径，所以 default
    // 模式直接允许；这里用一个未登记的可写工具验证它确实没有被豁免。
    let question = policy_input("AskUserQuestion", json!({}), ToolEffect::ReadOnly, None);
    assert_eq!(
        handle_tool_execute_before(&evaluator, &question)
            .await
            .unwrap(),
        PreToolDecision::Allow
    );
    let write = policy_input("Read", json!({}), ToolEffect::Mutating, None);
    assert!(matches!(
        handle_tool_execute_before(&evaluator, &write).await.unwrap(),
        PreToolDecision::Ask { .. }
    ));

    // 登记后：同一来源的 Read 不再进入权限判断。
    let registry = root
        .get::<permission_contracts::PermissionExemptToolsService>()
        .unwrap();
    let receipt = registry
        .call(|service, _| {
            service.register(
                ToolSourceId::new("test-source").unwrap(),
                Some(vec![ToolName::new("Read").unwrap()]),
            )
        })
        .unwrap();
    let question = policy_input("AskUserQuestion", json!({}), ToolEffect::ReadOnly, None);
    let read = policy_input("Read", json!({}), ToolEffect::Mutating, None);
    assert_eq!(
        handle_tool_execute_before(&evaluator, &question)
            .await
            .unwrap(),
        PreToolDecision::Allow
    );
    assert_eq!(
        handle_tool_execute_before(&evaluator, &read).await.unwrap(),
        PreToolDecision::Allow
    );
    // 豁免按来源匹配：别的来源注册的同名工具照常进入权限判断。
    let other_source = policy_input_from(
        "Read",
        json!({}),
        ToolEffect::Mutating,
        None,
        "another-source",
    );
    assert!(matches!(
        handle_tool_execute_before(&evaluator, &other_source)
            .await
            .unwrap(),
        PreToolDecision::Ask { .. }
    ));

    // 注销后恢复权限判断。
    registry
        .call(|service, _| service.unregister(&receipt))
        .unwrap();
    assert!(matches!(
        handle_tool_execute_before(&evaluator, &read).await.unwrap(),
        PreToolDecision::Ask { .. }
    ));

    plugin.dispose().await.unwrap();
}

/// 端到端：工具插件经 Cordis 服务登记豁免后，四个内置工具在全部六种权限模式下都不产生审批。
///
/// 这是“跳过权限检查的工具在任何模式下都不弹权限请求”的验收：对每个工具、每个模式，
/// 执行前判断都必须是 `Allow`；`Ask` 意味着工具运行时会派发 `tool.execute.ask`。
#[tokio::test]
async fn sdv_exempt_tools_never_ask_in_any_permission_mode() {
    use codeagent_plugin_permission::permission_modes;

    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let plugin = support::permission_evaluate::mount_permission(&root, vec![]).await;
    // bypassPermissions 要求环境变量读取可用：挂载真实环境服务，和 bypass 用例的夹具一致。
    let environment = support::permission_evaluate::mount_environment(&root).await;
    let evaluator = support::permission_evaluate::evaluator(&root);

    // 模拟三个工具插件的装配：各自用注册工具时的来源标识登记豁免。
    let registry = root
        .get::<permission_contracts::PermissionExemptToolsService>()
        .unwrap();
    let receipts = [
        (
            "tool_ask_user",
            vec!["AskUserQuestion"],
        ),
        ("subagent", vec!["Agent", "SendMessage"]),
        ("tool_task", vec!["TaskOutput"]),
    ]
    .into_iter()
    .map(|(source, tools)| {
        registry
            .call(|service, _| {
                service.register(
                    ToolSourceId::new(source).unwrap(),
                    Some(
                        tools
                            .iter()
                            .map(|tool| ToolName::new(*tool).unwrap())
                            .collect(),
                    ),
                )
            })
            .unwrap()
    })
    .collect::<Vec<_>>();

    // 每个工具用它自己插件的来源标识；未登记的同名工具仍受管（见上一个用例）。
    let cases = [
        ("tool_ask_user", "AskUserQuestion"),
        ("subagent", "Agent"),
        ("subagent", "SendMessage"),
        ("tool_task", "TaskOutput"),
    ];
    let modes = [
        permission_modes::DEFAULT_MODE_ID,
        permission_modes::PLAN_MODE_ID,
        permission_modes::ACCEPT_EDITS_MODE_ID,
        permission_modes::BYPASS_PERMISSIONS_MODE_ID,
        permission_modes::DONT_ASK_MODE_ID,
        permission_modes::AUTO_MODE_ID,
    ];
    for mode in modes {
        support::permission_evaluate::open(&root, mode).await;
        for (source, tool) in cases {
            // 工具声明为可写：豁免必须先于四层判断，否则 plan/dontAsk 等模式会拒绝或询问。
            let input = policy_input_from(tool, json!({}), ToolEffect::Mutating, None, source);
            assert_eq!(
                handle_tool_execute_before(&evaluator, &input).await.unwrap(),
                PreToolDecision::Allow,
                "{tool} must not ask in {mode} mode"
            );
        }
    }

    // 对照：同一会话、同一模式下，未登记的可写工具仍然进入权限判断。
    support::permission_evaluate::open(&root, permission_modes::DEFAULT_MODE_ID).await;
    let write = policy_input("Write", json!({}), ToolEffect::Mutating, None);
    assert!(matches!(
        handle_tool_execute_before(&evaluator, &write).await.unwrap(),
        PreToolDecision::Ask { .. }
    ));

    for receipt in &receipts {
        registry
            .call(|service, _| service.unregister(receipt))
            .unwrap();
    }
    environment.dispose().await.unwrap();
    plugin.dispose().await.unwrap();
}
