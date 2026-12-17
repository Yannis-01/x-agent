//! 工具执行前事件的处理：是否只读和目标路径取自工具注册信息；plan 模式的两个工具不需要审批。
pub mod support;
use codeagent_plugin_permission::permission_evaluate::handle_tool_execute_before::{
    handle_tool_execute_before, tool_call_from_policy,
};
use codeagent_plugin_permission::{
    ENTER_PLAN_MODE, EXIT_PLAN_MODE, PlanModeTools, is_plan_mode_tool,
};
use core_contracts::{AgentId, CallContext, CancellationToken, SessionId, ToolCallId};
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

/// 交互式问答工具本身就是向用户提问的通道：执行前不进入权限审批，
/// 让提问在工具调用时立即登记（否则用户要先过一层权限弹窗）。
#[tokio::test]
async fn sdv_ask_user_question_is_not_gated_by_permission() {
    let runtime = support::permission_evaluate::runtime();
    let root = runtime.context();
    let plugin = support::permission_evaluate::mount_permission(&root, vec![]).await;
    support::permission_evaluate::open(&root, "default").await;
    let evaluator = support::permission_evaluate::evaluator(&root);

    let question = policy_input("AskUserQuestion", json!({}), ToolEffect::ReadOnly, None);
    assert_eq!(
        handle_tool_execute_before(&evaluator, &question)
            .await
            .unwrap(),
        PreToolDecision::Allow
    );

    // 只读不免审批：没有允许规则的普通只读工具仍然进入询问。
    let read = policy_input("Read", json!({}), ToolEffect::ReadOnly, None);
    assert!(matches!(
        handle_tool_execute_before(&evaluator, &read).await.unwrap(),
        PreToolDecision::Ask { .. }
    ));

    plugin.dispose().await.unwrap();
}
