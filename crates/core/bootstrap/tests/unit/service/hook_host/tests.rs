//! 组合根 hook 宿主：agent / prompt 执行臂与未注入时的兜底。
use hook_management_contracts::{
    ExecuteCodeAgentHookRequest, HookDefinition, HookDialect, HookHandler, HookHost,
    HookInvocation, HookLevel, HookOrigin, HookSourceKind, PromptRequest, ReadonlyAgentRequest,
};
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use super::CoreHookHost;

fn origin() -> HookOrigin {
    HookOrigin {
        dialect: HookDialect::CodeAgent,
        id: "source".into(),
        level: HookLevel::User,
        kind: HookSourceKind::Settings,
        cwd: PathBuf::from("."),
        session_id: None,
        content_hash: "hash".into(),
        security: false,
    }
}

fn invocation(handler: HookHandler) -> HookInvocation {
    HookInvocation {
        environment_file: None,
        origin: origin(),
        definition: HookDefinition {
            id: Some("hook-1".into()),
            handler,
            timeout: None,
            timeout_ms: None,
            additional_context_limit: None,
            background: false,
            async_rewake: false,
            once: false,
            condition: None,
            status_message: None,
            shell: None,
            command_powershell: None,
            on_failure: Default::default(),
        },
        request: ExecuteCodeAgentHookRequest {
            invocation_id: None,
            recheck: None,
            hook_name: "PreToolUse".into(),
            cwd: PathBuf::from("."),
            session_id: "s-1".into(),
            input: json!({}),
            managed: false,
            decision_only: false,
            budget: Duration::from_secs(10),
            non_interactive: true,
        },
        deadline: None,
    }
}

#[tokio::test]
async fn agent_handler_runs_the_injected_readonly_agent() {
    let host = CoreHookHost::new();
    host.attach_readonly_agent(Arc::new(|request: ReadonlyAgentRequest| {
        Box::pin(async move {
            Ok(json!({
                "ok": true,
                "content": format!("{}", request.prompt),
                "session": request.session_id,
            }))
        })
    }));
    let output = host
        .execute(&invocation(HookHandler::Agent {
            prompt: "查依赖".into(),
            model: None,
        }))
        .await
        .expect("the agent handler runs");
    let value: serde_json::Value = serde_json::from_str(&output.stdout).expect("stdout is json");
    assert_eq!(value["ok"], json!(true));
    assert_eq!(value["content"], json!("查依赖"));
    assert_eq!(value["session"], json!("s-1"));
}

#[tokio::test]
async fn prompt_handler_runs_the_injected_model_completion() {
    let host = CoreHookHost::new();
    host.attach_prompt_runner(Arc::new(|request: PromptRequest| {
        Box::pin(async move { Ok(json!({ "ok": true, "content": request.prompt })) })
    }));
    let output = host
        .execute(&invocation(HookHandler::Prompt {
            prompt: "总结".into(),
            model: None,
        }))
        .await
        .expect("the prompt handler runs");
    let value: serde_json::Value = serde_json::from_str(&output.stdout).expect("stdout is json");
    assert_eq!(value["ok"], json!(true));
    assert_eq!(value["content"], json!("总结"));
}

#[tokio::test]
async fn without_an_injected_runner_the_handler_is_unavailable() {
    let host = CoreHookHost::new();
    let error = host
        .execute(&invocation(HookHandler::Agent {
            prompt: "查依赖".into(),
            model: None,
        }))
        .await
        .expect_err("no runner is attached");
    assert!(error.to_string().contains("readonly agent"));
}
