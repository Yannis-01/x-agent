mod support;
use codeagent_plugin_hook_management::callback::{CallbackHookHost, RustHookCallback};
use cordis_plugin_sdk::Runtime;
use hook_management_contracts::*;
use serde_json::json;
use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use support::*;
fn source(dialect: HookDialect, command: serde_json::Value) -> HookRegistration {
    let mut source = registration(definition("PreToolUse", command));
    source.origin.dialect = dialect;
    source
}
#[tokio::test]
async fn claude_regex_without_js_never_falls_back_to_regex_lite() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host::default());
    let mut declaration = source(
        HookDialect::Claude,
        json!({"type":"command","command":"never"}),
    );
    declaration.settings["hooks"]["PreToolUse"][0]["matcher"] = json!("Bash.*");
    let (fiber, service) = mount(&runtime, host.clone(), vec![declaration]).await;
    let result = service.0.invoke(request("PreToolUse")).await.unwrap();
    assert!(result.results.is_empty());
    assert_eq!(host.calls.load(Ordering::SeqCst), 0);
    assert!(
        result
            .diagnostics
            .iter()
            .any(|code| code == "hook.matcher.js_regex_runtime_missing")
    );
    fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn codeagent_aliases_do_not_leak_into_claude_or_codex() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(&runtime, Arc::new(Host::default()), vec![]).await;
    for dialect in [
        HookDialect::CodeAgent,
        HookDialect::Claude,
        HookDialect::Codex,
    ] {
        let mut declaration = source(dialect, json!({"type":"command","command":"fixture"}));
        let hooks = declaration.settings["hooks"].as_object_mut().unwrap();
        let value = hooks.remove("PreToolUse").unwrap();
        hooks.insert("BeforeToolUse".into(), value);
        let replaced = service.0.replace(vec![declaration]);
        assert_eq!(replaced.is_ok(), dialect == HookDialect::CodeAgent);
    }
    fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn codex_allow_with_rewrite_is_not_permission_approval() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host=Arc::new(Host{raw:HookRawOutput{exit_code:0,stdout:json!({"hookSpecificOutput":{"permissionDecision":"allow","updatedInput":{"text":"changed"}}}).to_string(),stderr:String::new(),environment_script:None},..Default::default()});
    let mut declaration = source(
        HookDialect::Codex,
        json!({"type":"command","command":"fixture"}),
    );
    declaration.settings["hooks"]["PreToolUse"][0]["matcher"] = json!("apply_patch");
    let (fiber, service) = mount(&runtime, host, vec![declaration]).await;
    let mut req = request("PreToolUse");
    req.input["tool_name"] = json!("Write");
    let result = service.0.invoke(req).await.unwrap();
    assert_eq!(result.decision, None);
    assert_eq!(result.updated_input, Some(json!({"text":"changed"})));
    fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn codex_invalid_output_fails_open_without_side_effect_fields() {
    for output in [
        json!({"continue":false}),
        json!({"hookSpecificOutput":{"permissionDecision":"ask"}}),
        json!({"hookSpecificOutput":{"permissionDecision":"allow"}}),
    ] {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let host = Arc::new(Host {
            raw: HookRawOutput {
                exit_code: 0,
                stdout: output.to_string(),
                stderr: String::new(),
                environment_script: None,
            },
            ..Default::default()
        });
        let (fiber, service) = mount(
            &runtime,
            host,
            vec![source(
                HookDialect::Codex,
                json!({"type":"command","command":"fixture"}),
            )],
        )
        .await;
        let result = service.0.invoke(request("PreToolUse")).await.unwrap();
        assert_eq!(result.decision, None);
        assert_eq!(result.outcome, HookOutcome::Failed);
        assert!(!result.stop_loop);
        assert!(result.updated_input.is_none());
        fiber.dispose().await.unwrap();
    }
}
#[tokio::test]
async fn codex_silent_exit_two_is_not_a_block() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            exit_code: 2,
            stdout: String::new(),
            stderr: String::new(),
            environment_script: None,
        },
        ..Default::default()
    });
    let (fiber, service) = mount(
        &runtime,
        host,
        vec![source(
            HookDialect::Codex,
            json!({"type":"command","command":"fixture"}),
        )],
    )
    .await;
    let result = service.0.invoke(request("PreToolUse")).await.unwrap();
    assert_eq!(result.decision, None);
    assert_eq!(result.outcome, HookOutcome::Failed);
    fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn replacement_does_not_change_inflight_snapshot_or_replay_old_disposer() {
    let callbacks = Arc::new(CallbackHookHost::new(Arc::new(Host::default())));
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let begin = started.clone();
    let end = release.clone();
    let callback: Arc<dyn RustHookCallback> = Arc::new(
        move |_: HookInvocation| -> HookFuture<'static, CallbackOutput> {
            let begin = begin.clone();
            let end = end.clone();
            Box::pin(async move {
                begin.notify_one();
                end.notified().await;
                Ok(CallbackOutput::Full(json!({"decision":"block"})))
            })
        },
    );
    callbacks
        .register_callback("old".into(), CallbackMode::Full, callback)
        .unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(&runtime, callbacks, vec![]).await;
    let lease = service
        .0
        .register(
            HookScope::Global,
            vec![source(
                HookDialect::CodeAgent,
                json!({"id":"old","type":"callback","callback":{"mode":"Full","callbackId":"old"}}),
            )],
        )
        .unwrap();
    let old = service.clone();
    let pending = tokio::spawn(async move { old.0.invoke(request("PreToolUse")).await.unwrap() });
    tokio::time::timeout(Duration::from_secs(2), started.notified())
        .await
        .unwrap();
    service.0.replace(vec![]).unwrap();
    lease.dispose().unwrap();
    release.notify_one();
    assert_eq!(pending.await.unwrap().decision, Some(HookDecision::Deny));
    assert!(
        service
            .0
            .invoke(request("PreToolUse"))
            .await
            .unwrap()
            .results
            .is_empty()
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn known_native_extension_events_are_unavailable_not_unknown() {
    for (dialect, event) in [
        (HookDialect::Claude, "PostToolBatch"),
        (HookDialect::Codex, "Interrupt"),
    ] {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let host = Arc::new(Host::default());
        let mut source = registration(definition(
            event,
            json!({"type":"command","command":"fixture"}),
        ));
        source.origin.dialect = dialect;
        let (fiber, service) = mount(&runtime, host.clone(), vec![source]).await;
        let result = service.0.invoke(request(event)).await.unwrap();
        assert!(
            result
                .diagnostics
                .iter()
                .any(|code| code.starts_with("hook.trigger_unavailable"))
        );
        assert!(
            !result
                .diagnostics
                .iter()
                .any(|code| code.starts_with("hook.unknown_event"))
        );
        assert_eq!(host.calls.load(Ordering::SeqCst), 0);
        fiber.dispose().await.unwrap();
    }
}

#[tokio::test]
async fn mapped_dialect_events_reach_the_executor() {
    for (dialect, event) in [
        (HookDialect::Claude, "UserPromptExpansion"),
        (HookDialect::Codex, "PreModelRequest"),
        (HookDialect::Codex, "PostModelRequest"),
    ] {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let host = Arc::new(Host::default());
        let mut source = registration(definition(
            event,
            json!({"type":"command","command":"fixture"}),
        ));
        source.origin.dialect = dialect;
        let (fiber, service) = mount(&runtime, host.clone(), vec![source]).await;
        service.0.invoke(request(event)).await.unwrap();
        assert_eq!(host.calls.load(Ordering::SeqCst), 1, "{event}");
        fiber.dispose().await.unwrap();
    }
}

#[tokio::test]
async fn codeagent_precompact_plain_stdout_becomes_custom_instructions() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            exit_code: 0,
            stdout: "keep implementation decisions\n".into(),
            stderr: String::new(),
            environment_script: None,
        },
        ..Default::default()
    });
    let mut declaration = source(
        HookDialect::CodeAgent,
        json!({"type":"command","command":"fixture"}),
    );
    let hooks = declaration.settings["hooks"].as_object_mut().unwrap();
    let value = hooks.remove("PreToolUse").unwrap();
    hooks.insert("PreCompact".into(), value);
    let (fiber, service) = mount(&runtime, host, vec![declaration]).await;
    let result = service.0.invoke(request("PreCompact")).await.unwrap();
    assert_eq!(result.results.len(), 1);
    assert_eq!(
        result.results[0].custom_instructions.as_deref(),
        Some("keep implementation decisions")
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn post_tool_use_keeps_both_output_replacement_fields() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            exit_code: 0,
            stdout: json!({
                "hookSpecificOutput": {
                    "hookEventName": "PostToolUse",
                    "updatedToolOutput": {"content": "general"},
                    "updatedMCPToolOutput": {"content": "mcp only"}
                }
            })
            .to_string(),
            stderr: String::new(),
            environment_script: None,
        },
        ..Default::default()
    });
    let (fiber, service) = mount(
        &runtime,
        host,
        vec![registration(definition(
            "PostToolUse",
            json!({"type":"command","command":"fixture"}),
        ))],
    )
    .await;
    let result = service.0.invoke(request("PostToolUse")).await.unwrap();
    assert_eq!(result.results.len(), 1);
    // 两个字段作用域不同，必须各自保留，不能二选一。
    assert_eq!(
        result.results[0].updated_tool_output,
        Some(json!({"content": "general"}))
    );
    assert_eq!(
        result.results[0].updated_mcp_tool_output,
        Some(json!({"content": "mcp only"}))
    );
    fiber.dispose().await.unwrap();
}
