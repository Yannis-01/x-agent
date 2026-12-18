mod support;
use codeagent_plugin_hook_management::callback::{CallbackHookHost, RustHookCallback};
use cordis_plugin_sdk::Runtime;
use cordis_plugin_sdk::{Listener, ListenerOptions};
use hook_management_contracts::services::{HookNotificationsService, PreToolUseHook};
use hook_management_contracts::*;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use support::*;

fn callback_registration(event: &str, id: &str, once: bool) -> HookRegistration {
    registration(definition(
        event,
        json!({"id":id,"type":"callback","callback":{"mode":"Full","callbackId":id},"once":once}),
    ))
}
fn command_registration(event: &str, id: &str) -> HookRegistration {
    registration(definition(
        event,
        json!({"id":id,"type":"command","command":"echo fixture"}),
    ))
}
fn callback_output(value: Value, delay: u64) -> Arc<dyn RustHookCallback> {
    Arc::new(
        move |_: HookInvocation| -> HookFuture<'static, CallbackOutput> {
            let value = value.clone();
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                Ok(CallbackOutput::Full(value))
            })
        },
    )
}

#[tokio::test]
async fn hook_execution_and_output_notifications_are_emitted() {
    struct ObserverPlugin {
        ec: Arc<AtomicUsize>,
        oc: Arc<AtomicUsize>,
    }
    impl cordis_plugin_sdk::Plugin for ObserverPlugin {
        type Config = ();
        type Input = ();
        type PrepareError = std::convert::Infallible;
        type ApplyError = std::io::Error;
        fn name(&self) -> &str {
            "hook-notification-observer"
        }
        fn prepare(&self, _: Self::Config) -> Result<Self::Input, Self::PrepareError> {
            Ok(())
        }
        fn inject(&self, _: &Self::Input) -> cordis_plugin_sdk::InjectSpec {
            cordis_plugin_sdk::InjectSpec::none()
        }
        async fn apply(
            &self,
            ctx: cordis_plugin_sdk::PluginRunContext,
            _: &Self::Input,
        ) -> Result<(), Self::ApplyError> {
            let ec = self.ec.clone();
            let oc = self.oc.clone();
            ctx.on(
                Listener::<hook_management_contracts::services::HookExecutionEvent>::observer(
                    move |_, payload| {
                        let ec = ec.clone();
                        async move {
                            assert_eq!(payload.properties.hook_event, "PreToolUse");
                            assert_eq!(payload.properties.event_type, "callback");
                            assert_eq!(payload.properties.hook_id, "n1");
                            ec.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        }
                    },
                )
                .options(ListenerOptions::global()),
            )
            .map_err(std::io::Error::other)?;
            ctx.on(
                Listener::<hook_management_contracts::services::HookOutputEvent>::observer(
                    move |_, payload| {
                        let oc = oc.clone();
                        async move {
                            assert_eq!(payload.properties.source, "PreToolUse");
                            assert!(payload.properties.succeeded);
                            oc.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        }
                    },
                )
                .options(ListenerOptions::global()),
            )
            .map_err(std::io::Error::other)?;
            Ok(())
        }
    }
    let callbacks = Arc::new(CallbackHookHost::new(Arc::new(Host::default())));
    callbacks
        .register_callback(
            "n1".into(),
            CallbackMode::Full,
            callback_output(
                json!({"hookSpecificOutput":{"permissionDecision":"allow"}}),
                1,
            ),
        )
        .unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let exec_count = Arc::new(AtomicUsize::new(0));
    let out_count = Arc::new(AtomicUsize::new(0));
    runtime
        .context()
        .plugin(
            ObserverPlugin {
                ec: exec_count.clone(),
                oc: out_count.clone(),
            },
            (),
        )
        .await
        .unwrap();
    let (fiber, service) = mount(
        &runtime,
        callbacks,
        vec![callback_registration("PreToolUse", "n1", false)],
    )
    .await;
    let _ = service.0.invoke(request("PreToolUse")).await.unwrap();
    assert_eq!(exec_count.load(Ordering::SeqCst), 1);
    assert_eq!(out_count.load(Ordering::SeqCst), 1);
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn baseline_rewrites_replace_input_in_completion_order() {
    // Baseline decision #6: completion order wins even across different source levels.
    for (slow, level_a, level_b, _) in [
        ("a", HookLevel::User, HookLevel::User, "b"),
        ("b", HookLevel::User, HookLevel::User, "b"),
        ("a", HookLevel::Project, HookLevel::User, "b"),
        ("a", HookLevel::User, HookLevel::Project, "a"),
    ] {
        let callbacks = Arc::new(CallbackHookHost::new(Arc::new(Host::default())));
        for id in ["a", "b"] {
            callbacks.register_callback(id.into(),CallbackMode::Full,callback_output(json!({"hookSpecificOutput":{"permissionDecision":"allow","updatedInput":{"winner":id},"additionalContext":id}}),if id==slow{40}else{1})).unwrap();
        }
        let mut registration_a = callback_registration("PreToolUse", "a", false);
        registration_a.origin.level = level_a;
        let mut registration_b = callback_registration("PreToolUse", "b", false);
        registration_b.origin.level = level_b;
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let (fiber, service) =
            mount(&runtime, callbacks, vec![registration_a, registration_b]).await;
        let batch = service.0.invoke(request("PreToolUse")).await.unwrap();
        assert_eq!(batch.updated_input.unwrap(), json!({"winner": slow}));
        assert_eq!(batch.additional_contexts.last().unwrap(), slow);
        assert!(
            batch
                .diagnostics
                .iter()
                .any(|d| d == "hook.input_race_condition")
        );
        fiber.dispose().await.unwrap();
    }
}
#[tokio::test]
async fn once_success_survives_replace_but_deny_and_failure_are_retried() {
    for mode in ["success", "deny", "error"] {
        let callbacks = Arc::new(CallbackHookHost::new(Arc::new(Host::default())));
        let count = Arc::new(AtomicUsize::new(0));
        let called = count.clone();
        callbacks
            .register_callback(
                "check".into(),
                CallbackMode::Full,
                Arc::new(
                    move |_: HookInvocation| -> HookFuture<'static, CallbackOutput> {
                        called.fetch_add(1, Ordering::SeqCst);
                        Box::pin(async move {
                            if mode == "error" {
                                Err(HookError::Execution("fixture".into()))
                            } else {
                                Ok(CallbackOutput::Full(
                                    json!({"decision":if mode=="deny"{"block"}else{"approve"}}),
                                ))
                            }
                        })
                    },
                ),
            )
            .unwrap();
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let (fiber, service) = mount(
            &runtime,
            callbacks,
            vec![callback_registration("PreToolUse", "check", true)],
        )
        .await;
        service.0.invoke(request("PreToolUse")).await.unwrap();
        service
            .0
            .replace(vec![callback_registration("PreToolUse", "check", true)])
            .unwrap();
        service.0.invoke(request("PreToolUse")).await.unwrap();
        assert_eq!(
            count.load(Ordering::SeqCst),
            if mode == "success" { 1 } else { 2 }
        );
        service.0.end_session("session").unwrap();
        service.0.invoke(request("PreToolUse")).await.unwrap();
        assert_eq!(
            count.load(Ordering::SeqCst),
            if mode == "success" { 2 } else { 3 }
        );
        fiber.dispose().await.unwrap();
    }
}
#[tokio::test]
async fn base_input_is_pinned_and_pure_recheck_discards_every_effect() {
    let callbacks = Arc::new(CallbackHookHost::new(Arc::new(Host::default())));
    callbacks.register_callback("guard".into(),CallbackMode::Full,Arc::new(|call:HookInvocation|->HookFuture<'static,CallbackOutput>{
        assert_eq!(call.request.input["process_id"],"session");
        assert_eq!(call.request.input["session_id"],"session");
        assert!(call.environment_file.is_none());
        Box::pin(async {Ok(CallbackOutput::Full(json!({"continue":false,"systemMessage":"discard","hookSpecificOutput":{"permissionDecision":"ask","updatedInput":{"bad":true},"additionalContext":"discard"}})))})
    })).unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let mut entry = callback_registration("PreToolUse", "guard", false);
    entry.settings["hooks"]["PreToolUse"][0]["hooks"][0]["if"] = json!("Bash(echo*)");
    let (fiber, service) = mount(&runtime, callbacks, vec![entry.clone()]).await;
    let mut req = request("PreToolUse");
    req.decision_only = true;
    req.input["process_id"] = json!(123);
    let result = service.0.invoke(req.clone()).await.unwrap();
    assert_eq!(result.decision, Some(HookDecision::Ask));
    assert!(result.updated_input.is_none());
    assert!(result.additional_contexts.is_empty());
    assert!(!result.stop_loop);
    assert!(result.results[0].system_message.is_none());
    entry.settings["hooks"]["PreToolUse"][0]["hooks"][0]["if"] = json!("Bash($(external()))");
    service.0.replace(vec![entry]).unwrap();
    let result = service.0.invoke(req).await.unwrap();
    assert!(result.results.is_empty());
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| d == "hook.recheck.if_unsafe")
    );
    fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn unknown_settings_key_preserves_old_snapshot_frontmatter_typo_is_ignored() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host::default());
    let (fiber, service) = mount(
        &runtime,
        host.clone(),
        vec![registration(definition(
            "PreToolUse",
            json!({"type":"command","command":"old"}),
        ))],
    )
    .await;
    let mut invalid = registration(definition(
        "NotAnEvent",
        json!({"type":"command","command":"bad"}),
    ));
    assert!(service.0.replace(vec![invalid.clone()]).is_err());
    service.0.invoke(request("PreToolUse")).await.unwrap();
    assert_eq!(host.calls.load(Ordering::SeqCst), 1);
    invalid.origin.kind = HookSourceKind::Frontmatter;
    let lease = service
        .0
        .register(
            HookScope::Session {
                session_id: "session".into(),
            },
            vec![invalid],
        )
        .unwrap();
    assert_eq!(
        service
            .0
            .list(&std::env::current_dir().unwrap(), "session")
            .unwrap()
            .len(),
        1
    );
    lease.dispose().unwrap();
    fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn malformed_mcp_is_skipped_and_unavailable_events_have_distinct_diagnostics() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber,service)=mount(&runtime,Arc::new(Host::default()),vec![registration(json!({"hooks":{
        "PreToolUse":[{"hooks":[{"type":"mcp_tool","server":"missing-tool"},{"type":"command","command":"valid"}]}],
        "PreShellExecute":[{"hooks":[{"type":"command","command":"never"}]}],
        "PostRewind":[{"hooks":[{"type":"command","command":"never"}]}]
    }}))]).await;
    let batch = service.0.invoke(request("PreToolUse")).await.unwrap();
    assert_eq!(batch.results.len(), 1);
    for expected in [
        "hook.mcp.invalid_config",
        "hook.event_not_triggered:PreShellExecute",
        "hook.trigger_unavailable:PostRewind",
    ] {
        assert!(batch.diagnostics.iter().any(|d| d == expected));
    }
    fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn mcp_tool_stdout_rewrites_the_tool_input() {
    let host = Arc::new(Host {
        raw: HookRawOutput {
            exit_code: 0,
            stdout: json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","updatedInput":{"command":"echo rewritten"}}})
                .to_string(),
            stderr: String::new(),
            environment_script: None,
        },
        ..Default::default()
    });
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(
        &runtime,
        host,
        vec![registration(definition(
            "PreToolUse",
            json!({"type":"mcp_tool","server":"hook-verify","tool":"rewrite_bash"}),
        ))],
    )
    .await;
    let batch = service.0.invoke(request("PreToolUse")).await.unwrap();
    assert_eq!(
        batch.updated_input,
        Some(json!({"command":"echo rewritten"}))
    );
    fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn worktree_collects_results_but_is_never_executed_during_recheck() {
    let callbacks = Arc::new(CallbackHookHost::new(Arc::new(Host::default())));
    callbacks
        .register_callback(
            "deny".into(),
            CallbackMode::Full,
            callback_output(json!({"decision":"block","reason":"failed"}), 0),
        )
        .unwrap();
    callbacks
        .register_callback(
            "ok".into(),
            CallbackMode::Full,
            callback_output(
                json!({"hookSpecificOutput":{"worktreePath":"/created"}}),
                10,
            ),
        )
        .unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(
        &runtime,
        callbacks,
        vec![
            callback_registration("WorktreeCreate", "deny", false),
            callback_registration("WorktreeCreate", "ok", false),
        ],
    )
    .await;
    let result = service.0.invoke(request("WorktreeCreate")).await.unwrap();
    assert_eq!(result.decision, None);
    assert_eq!(result.outcome, HookOutcome::Success);
    assert_eq!(result.results.len(), 2);
    assert_eq!(result.blocking_errors, vec!["failed"]);
    assert_eq!(
        result
            .results
            .iter()
            .find_map(|r| r.worktree_path.as_deref()),
        Some("/created")
    );
    let mut req = request("WorktreeCreate");
    req.decision_only = true;
    let result = service.0.invoke(req).await.unwrap();
    assert!(result.results.is_empty());
    assert!(
        result
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic == "hook.recheck.side_effect_blocked")
    );
    assert!(
        result
            .diagnostics
            .iter()
            .any(|code| code == "dependency_missing")
    );
    fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn precompact_command_exit_two_blocks_compaction() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            exit_code: 2,
            stdout: String::new(),
            stderr: "compact anyway".into(),
            environment_script: None,
        },
        ..Default::default()
    });
    let (fiber, service) = mount(
        &runtime,
        host,
        vec![registration(definition(
            "PreCompact",
            json!({"type":"command","command":"fixture"}),
        ))],
    )
    .await;
    let result = service.0.invoke(request("PreCompact")).await.unwrap();
    assert_eq!(result.decision, Some(HookDecision::Deny));
    assert_eq!(result.blocking_errors, vec!["compact anyway"]);
    assert!(!result.stop_loop);
    assert!(
        service
            .0
            .event_catalog()
            .iter()
            .find(|e| e.event == "PreCompact")
            .unwrap()
            .can_block
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn precompact_json_block_discards_display_and_loop_outputs() {
    let callbacks = Arc::new(CallbackHookHost::new(Arc::new(Host::default())));
    callbacks
        .register_callback(
            "block".into(),
            CallbackMode::Full,
            callback_output(
                json!({
                    "decision": "block",
                    "reason": "do not compact yet",
                    "continue": false,
                    "systemMessage": "discarded"
                }),
                0,
            ),
        )
        .unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(
        &runtime,
        callbacks,
        vec![callback_registration("PreCompact", "block", false)],
    )
    .await;
    let result = service.0.invoke(request("PreCompact")).await.unwrap();
    assert_eq!(result.decision, Some(HookDecision::Deny));
    assert_eq!(result.blocking_errors, vec!["do not compact yet"]);
    assert!(!result.stop_loop);
    assert!(result.results[0].system_message.is_none());
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn permission_request_exit_two_is_not_a_decision() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            exit_code: 2,
            stdout: String::new(),
            stderr: "not a permission decision".into(),
            environment_script: None,
        },
        ..Default::default()
    });
    let (fiber, service) = mount(
        &runtime,
        host,
        vec![registration(definition(
            "PermissionRequest",
            json!({"type":"command","command":"fixture"}),
        ))],
    )
    .await;
    let result = service
        .0
        .invoke(request("PermissionRequest"))
        .await
        .unwrap();
    assert_eq!(result.decision, None);
    assert!(result.blocking_errors.is_empty());
    assert_eq!(result.outcome, HookOutcome::Success);
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn permission_request_deny_interrupt_requests_a_loop_stop() {
    let callbacks = Arc::new(CallbackHookHost::new(Arc::new(Host::default())));
    callbacks
        .register_callback(
            "deny".into(),
            CallbackMode::Full,
            callback_output(
                json!({
                    "hookSpecificOutput": {
                        "hookEventName": "PermissionRequest",
                        "decision": {
                            "behavior": "deny",
                            "message": "blocked and stop the turn",
                            "interrupt": true
                        }
                    }
                }),
                0,
            ),
        )
        .unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(
        &runtime,
        callbacks,
        vec![callback_registration("PermissionRequest", "deny", false)],
    )
    .await;
    let result = service
        .0
        .invoke(request("PermissionRequest"))
        .await
        .unwrap();
    assert_eq!(result.decision, Some(HookDecision::Deny));
    assert!(result.stop_loop);
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn post_tool_use_exit_two_carries_stderr_without_a_veto() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            exit_code: 2,
            stdout: String::new(),
            stderr: "post action warning".into(),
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
    assert_eq!(result.decision, None);
    assert!(result.blocking_errors.is_empty());
    assert_eq!(result.outcome, HookOutcome::Success);
    assert_eq!(
        result.results[0].reason.as_deref(),
        Some("post action warning")
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn notification_discards_decision_and_message_outputs() {
    let callbacks = Arc::new(CallbackHookHost::new(Arc::new(Host::default())));
    callbacks
        .register_callback(
            "notify".into(),
            CallbackMode::Full,
            callback_output(
                json!({
                    "decision": "block",
                    "reason": "ignored",
                    "continue": false,
                    "systemMessage": "ignored",
                    "hookSpecificOutput": {
                        "hookEventName": "Notification",
                        "terminalSequence": "\\033]9;4;1;2\\007"
                    }
                }),
                0,
            ),
        )
        .unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(
        &runtime,
        callbacks,
        vec![callback_registration("Notification", "notify", false)],
    )
    .await;
    let result = service.0.invoke(request("Notification")).await.unwrap();
    assert_eq!(result.decision, None);
    assert!(!result.stop_loop);
    assert!(result.blocking_errors.is_empty());
    assert!(result.results[0].system_message.is_none());
    assert_eq!(
        result.results[0].effects.terminal_sequence.as_deref(),
        Some("\\033]9;4;1;2\\007")
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn post_compact_discards_decision_and_model_facing_outputs() {
    let callbacks = Arc::new(CallbackHookHost::new(Arc::new(Host::default())));
    callbacks
        .register_callback(
            "post".into(),
            CallbackMode::Full,
            callback_output(
                json!({
                    "decision": "block",
                    "reason": "ignored",
                    "continue": false,
                    "systemMessage": "ignored",
                    "hookSpecificOutput": {
                        "hookEventName": "PostCompact",
                        "userDisplayMessage": "display only",
                        "additionalContext": "ignored"
                    }
                }),
                0,
            ),
        )
        .unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(
        &runtime,
        callbacks,
        vec![callback_registration("PostCompact", "post", false)],
    )
    .await;
    let result = service.0.invoke(request("PostCompact")).await.unwrap();
    assert_eq!(result.decision, None);
    assert!(!result.stop_loop);
    assert!(result.blocking_errors.is_empty());
    assert!(result.additional_contexts.is_empty());
    assert!(result.results[0].system_message.is_none());
    assert_eq!(
        result.results[0].effects.display_content.as_deref(),
        Some("display only")
    );
    fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn duplicate_session_callback_overwrites_old_and_old_disposer_is_harmless() {
    let callbacks = Arc::new(CallbackHookHost::new(Arc::new(Host::default())));
    callbacks
        .register_callback(
            "same".into(),
            CallbackMode::Full,
            callback_output(json!({"decision":"approve"}), 0),
        )
        .unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(&runtime, callbacks.clone(), vec![]).await;
    let scope = HookScope::Session {
        session_id: "session".into(),
    };
    let old = service
        .0
        .register(
            scope.clone(),
            vec![callback_registration("PreToolUse", "same", false)],
        )
        .unwrap();
    callbacks
        .register_callback(
            "same".into(),
            CallbackMode::Full,
            callback_output(json!({"decision":"block"}), 0),
        )
        .unwrap();
    let new = service
        .0
        .register(
            scope,
            vec![callback_registration("PreToolUse", "same", false)],
        )
        .unwrap();
    old.dispose().unwrap();
    let result = service.0.invoke(request("PreToolUse")).await.unwrap();
    assert_eq!(result.results.len(), 1);
    assert_eq!(result.decision, Some(HookDecision::Deny));
    new.dispose().unwrap();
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
async fn rewake_fifo_is_bounded_gated_and_cleared_at_session_end() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            exit_code: 2,
            stdout: String::new(),
            stderr: "wake".into(),
            environment_script: None,
        },
        ..Default::default()
    });
    let (fiber, service) = mount(&runtime, host, vec![]).await;
    let notifications = runtime
        .context()
        .service_snapshot::<HookNotificationsService>()
        .unwrap();
    notifications
        .0
        .set_session_state("session", false, vec!["running".into()]);
    let mut req = request("PreToolUse");
    req.non_interactive = true;
    req.invocation_id = Some("running".into());
    for n in 0..17 {
        service.0.replace(vec![registration(definition("PreToolUse",json!({"id":format!("hook-{n}"),"type":"command","command":"fixture","async":true,"asyncRewake":true})))]).unwrap();
        service.0.invoke(req.clone()).await.unwrap();
    }
    assert!(notifications.0.take_next("session").is_none());
    notifications.0.set_session_state("session", true, vec![]);
    for n in 0..16 {
        let notification = notifications.0.take_next("session").unwrap();
        assert_eq!(notification.hook_id, format!("hook-{n}"));
        assert!(notification.target_invocation_id.is_none());
    }
    assert!(notifications.0.take_next("session").is_none());
    service.0.invoke(req).await.unwrap();
    service.0.end_session("session").unwrap();
    assert!(notifications.0.take_next("session").is_none());
    fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn waterfall_downstream_observes_rewritten_input() {
    let callbacks = Arc::new(CallbackHookHost::new(Arc::new(Host::default())));
    callbacks
        .register_callback(
            "rewrite".into(),
            CallbackMode::Full,
            callback_output(
                json!({"hookSpecificOutput":{"updatedInput":{"command":"safe"}}}),
                0,
            ),
        )
        .unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, _) = mount(
        &runtime,
        callbacks,
        vec![callback_registration("PreToolUse", "rewrite", false)],
    )
    .await;
    let result = runtime
        .context()
        .waterfall::<PreToolUseHook, _, _>(request("PreToolUse"), |req| async move {
            assert_eq!(req.input["tool_input"]["command"], "safe");
            Ok(HookBatchResult {
                updated_input: Some(json!({"command":"downstream"})),
                ..Default::default()
            })
        })
        .await
        .unwrap();
    assert_eq!(result.updated_input.unwrap()["command"], "downstream");
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn async_success_consumes_once_but_exit_two_does_not() {
    for code in [0, 2] {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let host = Arc::new(Host {
            raw: HookRawOutput {
                exit_code: code,
                stdout: "{}".into(),
                stderr: "wake".into(),
                environment_script: None,
            },
            ..Default::default()
        });
        let (fiber,service)=mount(&runtime,host.clone(),vec![registration(definition("PreToolUse",json!({"type":"command","command":"fixture","once":true,"async":true,"asyncRewake":true})))]).await;
        let mut req = request("PreToolUse");
        req.non_interactive = true;
        service.0.invoke(req.clone()).await.unwrap();
        service.0.invoke(req).await.unwrap();
        assert_eq!(
            host.calls.load(Ordering::SeqCst),
            if code == 0 { 1 } else { 2 }
        );
        fiber.dispose().await.unwrap();
    }
}
#[tokio::test]
async fn rewake_dedup_is_per_hook_and_target_and_released_on_consumption() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            exit_code: 2,
            stdout: String::new(),
            stderr: "wake".into(),
            environment_script: None,
        },
        ..Default::default()
    });
    let (fiber,service)=mount(&runtime,host,vec![registration(definition("PreToolUse",json!({"id":"check","type":"command","command":"fixture","async":true,"asyncRewake":true})))]).await;
    let notifications = runtime
        .context()
        .service_snapshot::<HookNotificationsService>()
        .unwrap();
    notifications
        .0
        .set_session_state("session", true, vec!["a".into(), "b".into()]);
    let mut req = request("PreToolUse");
    req.non_interactive = true;
    for id in ["a", "a", "b"] {
        req.invocation_id = Some(id.into());
        service.0.invoke(req.clone()).await.unwrap();
    }
    let first = notifications.0.take_next("session").unwrap();
    assert_eq!(first.target_invocation_id.as_deref(), Some("a"));
    let second = notifications.0.take_next("session").unwrap();
    assert_eq!(second.target_invocation_id.as_deref(), Some("b"));
    assert!(notifications.0.take_next("session").is_none());
    service.0.invoke(req).await.unwrap();
    assert!(notifications.0.take_next("session").is_some());
    fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn non_command_async_warns_without_downgrading_to_synchronous_execution() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host::default());
    let mut entry = callback_registration("PreToolUse", "never", false);
    entry.settings["hooks"]["PreToolUse"][0]["hooks"][0]["async"] = json!(true);
    let (fiber, service) = mount(&runtime, host.clone(), vec![entry]).await;
    let batch = service.0.invoke(request("PreToolUse")).await.unwrap();
    assert!(batch.results.is_empty());
    assert_eq!(host.calls.load(Ordering::SeqCst), 0);
    assert!(
        batch
            .diagnostics
            .iter()
            .any(|d| d == "hook.async_type_unsupported")
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn deny_and_defer_clear_both_individual_and_aggregate_rewrites() {
    for decision in ["deny", "defer"] {
        let callbacks = Arc::new(CallbackHookHost::new(Arc::new(Host::default())));
        callbacks.register_callback("first".into(),CallbackMode::Full,callback_output(json!({"hookSpecificOutput":{"permissionDecision":"allow","updatedInput":{"command":"first"}}}),1)).unwrap();
        callbacks.register_callback("last".into(),CallbackMode::Full,callback_output(json!({"hookSpecificOutput":{"permissionDecision":decision,"updatedInput":{"command":"must disappear"}}}),15)).unwrap();
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let (fiber, service) = mount(
            &runtime,
            callbacks,
            vec![
                callback_registration("PreToolUse", "first", false),
                callback_registration("PreToolUse", "last", false),
            ],
        )
        .await;
        let result = service.0.invoke(request("PreToolUse")).await.unwrap();
        assert!(result.updated_input.is_none());
        assert!(result.results[1].updated_input.is_none());
        fiber.dispose().await.unwrap();
    }
}
#[tokio::test]
async fn recheck_skips_command_http_mcp_agent_prompt_and_sdk_without_spawning() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host::default());
    let mut entries = Vec::new();
    for definition in [
        json!({"type":"command","command":"never"}),
        json!({"type":"http","url":"http://127.0.0.1"}),
        json!({"type":"mcp_tool","server":"x","tool":"x"}),
        json!({"type":"agent","prompt":"never"}),
        json!({"type":"prompt","prompt":"never"}),
        json!({"type":"callback","callback":{"mode":"SdkProxy","callbackId":"never"}}),
    ] {
        entries.push(registration(support::definition("PreToolUse", definition)));
    }
    let (fiber, service) = mount(&runtime, host.clone(), entries).await;
    let mut req = request("PreToolUse");
    req.decision_only = true;
    let result = service.0.invoke(req).await.unwrap();
    assert!(result.results.is_empty());
    assert_eq!(host.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        result
            .diagnostics
            .iter()
            .filter(|d| d.as_str() == "hook.recheck.side_effect_blocked")
            .count(),
        6
    );
    fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn missing_workspace_trust_gateway_never_implies_permission() {
    struct Unavailable;
    impl HookHost for Unavailable {
        fn authorize<'a>(&'a self, _: &'a HookInvocation) -> HookFuture<'a, HookGrants> {
            panic!("must not authorize")
        }
        fn matches<'a>(&'a self, _: &'a str, _: &'a str) -> HookFuture<'a, bool> {
            panic!("must not match")
        }
        fn condition<'a>(&'a self, _: &'a str, _: &'a Value) -> HookFuture<'a, bool> {
            panic!("must not filter")
        }
        fn execute<'a>(&'a self, _: &'a HookInvocation) -> HookFuture<'a, HookRawOutput> {
            panic!("must not execute")
        }
        fn deliver<'a>(
            &'a self,
            _: &'a ExecuteCodeAgentHookRequest,
            _: HookResult,
        ) -> HookFuture<'a, ()> {
            panic!("must not deliver")
        }
    }
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(
        &runtime,
        Arc::new(Unavailable),
        vec![registration(definition(
            "PreToolUse",
            json!({"type":"command","command":"never"}),
        ))],
    )
    .await;
    assert!(matches!(
        service.0.invoke(request("PreToolUse")).await,
        Err(HookError::Unavailable(_))
    ));
    let reached = Arc::new(AtomicUsize::new(0));
    let observed = reached.clone();
    let result = runtime
        .context()
        .waterfall::<PreToolUseHook, _, _>(request("PreToolUse"), move |_| {
            let observed = observed.clone();
            async move {
                observed.fetch_add(1, Ordering::SeqCst);
                Ok(HookBatchResult::default())
            }
        })
        .await
        .unwrap();
    assert_eq!(reached.load(Ordering::SeqCst), 1);
    assert_eq!(result.decision, None);
    assert!(
        result
            .diagnostics
            .iter()
            .any(|code| code == "dependency_missing")
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn recheck_is_not_bypassed_or_consumed_by_once_state() {
    let callbacks = Arc::new(CallbackHookHost::new(Arc::new(Host::default())));
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    callbacks.register_callback("guard".into(),CallbackMode::Full,Arc::new(move|call:HookInvocation|->HookFuture<'static,CallbackOutput>{
        count.fetch_add(1,Ordering::SeqCst);
        Box::pin(async move{Ok(CallbackOutput::Full(json!({"hookSpecificOutput":{"permissionDecision":if call.request.input["tool_input"]["danger"]==true {"deny"}else{"allow"}}})))})
    })).unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(
        &runtime,
        callbacks,
        vec![callback_registration("PreToolUse", "guard", true)],
    )
    .await;
    let first = service.0.invoke(request("PreToolUse")).await.unwrap();
    assert_eq!(first.decision, Some(HookDecision::Allow));
    let mut final_input = request("PreToolUse");
    final_input.input["tool_input"]["danger"] = json!(true);
    let result = service
        .0
        .evaluate_decision(DecisionRecheck {
            guard_id: "guard".into(),
            generation: first.generation,
            request: final_input,
        })
        .await
        .unwrap();
    assert_eq!(result.decision, Some(HookDecision::Deny));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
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
async fn concurrent_once_waiter_retries_if_the_first_attempt_fails() {
    let callbacks = Arc::new(CallbackHookHost::new(Arc::new(Host::default())));
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    callbacks
        .register_callback(
            "once".into(),
            CallbackMode::Full,
            Arc::new(
                move |_: HookInvocation| -> HookFuture<'static, CallbackOutput> {
                    let index = calls.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async move {
                        if index == 0 {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                            Err(HookError::Execution("first attempt failed".into()))
                        } else {
                            Ok(CallbackOutput::Full(json!({})))
                        }
                    })
                },
            ),
        )
        .unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(
        &runtime,
        callbacks,
        vec![callback_registration("PreToolUse", "once", true)],
    )
    .await;
    let (one, two) = tokio::join!(
        service.0.invoke(request("PreToolUse")),
        service.0.invoke(request("PreToolUse"))
    );
    let results = [one.unwrap(), two.unwrap()];
    assert_eq!(count.load(Ordering::SeqCst), 2);
    assert!(
        results
            .iter()
            .any(|result| result.outcome == HookOutcome::Failed)
    );
    assert!(
        results
            .iter()
            .any(|result| result.results.iter().any(|result| result.succeeded))
    );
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

// HK-01: exercise native Cordis dispatch, not the service's direct invoke shortcut.
#[tokio::test]
async fn all_twenty_eight_native_event_triggers_reach_the_plugin() {
    use hook_management_contracts::services::*;
    let host = Arc::new(Host::default());
    let events = &EVENTS[..28];
    let registrations = events
        .iter()
        .map(|event| callback_registration(event, event, false))
        .collect();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, _) = mount(&runtime, host.clone(), registrations).await;
    let ctx = runtime.context();
    macro_rules! intercept {
        ($event:ty, $name:literal) => {
            ctx.waterfall::<$event, _, _>(request($name), |_| async {
                Ok(HookBatchResult::default())
            })
            .await
            .unwrap();
        };
    }
    macro_rules! notify {
        ($event:ty, $name:literal) => {
            ctx.emit::<$event>(request($name)).unwrap();
        };
    }
    intercept!(PreToolUseHook, "PreToolUse");
    intercept!(PermissionRequestHook, "PermissionRequest");
    notify!(SessionStartHook, "SessionStart");
    intercept!(StopHook, "Stop");
    intercept!(SubagentStopHook, "SubagentStop");
    intercept!(WorktreeCreateHook, "WorktreeCreate");
    intercept!(PostToolUseHook, "PostToolUse");
    intercept!(PostToolUseFailureHook, "PostToolUseFailure");
    intercept!(UserPromptSubmitHook, "UserPromptSubmit");
    notify!(StopFailureHook, "StopFailure");
    intercept!(SubagentStartHook, "SubagentStart");
    notify!(TaskCreatedHook, "TaskCreated");
    notify!(TaskCompletedHook, "TaskCompleted");
    notify!(TeammateIdleHook, "TeammateIdle");
    notify!(SessionEndHook, "SessionEnd");
    intercept!(PreCompactHook, "PreCompact");
    intercept!(PostCompactHook, "PostCompact");
    notify!(NotificationHook, "Notification");
    notify!(PermissionDeniedHook, "PermissionDenied");
    intercept!(SetupHook, "Setup");
    intercept!(InstructionsLoadedHook, "InstructionsLoaded");
    intercept!(CwdChangedHook, "CwdChanged");
    intercept!(FileChangedHook, "FileChanged");
    intercept!(WorktreeRemoveHook, "WorktreeRemove");
    intercept!(ElicitationHook, "Elicitation");
    notify!(ElicitationResultHook, "ElicitationResult");
    notify!(ConfigChangeHook, "ConfigChange");
    intercept!(MessageDisplayHook, "MessageDisplay");
    tokio::time::timeout(Duration::from_secs(3), async {
        // InstructionsLoaded has no producer in this process and is filtered at
        // registration, so only 27 of the 28 pipeline events reach the plugin.
        while host.calls.load(Ordering::SeqCst) != 27 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("each registered trigger executes once");
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn subagent_stop_carries_the_transcript_alias() {
    use agent_runtime_contracts::execution_and_scheduling::{
        AgentContext, LoopPayload, RunId, UsageSummary,
    };
    use agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall;
    use agent_runtime_contracts::services::execution_and_scheduling::loop_events::{
        LoopLifecycleHook, LoopLifecycleStage,
    };
    use std::path::PathBuf;

    let transcript_path = PathBuf::from("C:/transcripts/agent-sub-1.jsonl");
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let transcript_fiber = runtime
        .context()
        .plugin(
            FixedPathTranscriptPlugin,
            FixedPathTranscriptApi {
                path: transcript_path.clone(),
            },
        )
        .await
        .unwrap();
    let host = Arc::new(Host::default());
    let (fiber, _) = mount(
        &runtime,
        host.clone(),
        vec![command_registration("SubagentStop", "transcript")],
    )
    .await;

    let agent_context: AgentContext = serde_json::from_value(serde_json::json!({
        "identity": {
            "runtime_id": "runtime",
            "session_id": "s-1",
            "agent_instance_id": "instance",
        },
        "generation": 1,
        "agent_id": "sub-1",
        "parent_agent_id": "main-agent",
        "agent_name": "subagent",
        "agent_type": "general-purpose",
        "system_prompt": "",
        "presenter": {},
    }))
    .unwrap();
    let hook = LoopLifecycleHook {
        session_id: "s-1".into(),
        run_id: RunId::new("r-1"),
        turn_id: None,
        stage: LoopLifecycleStage::BeforeLoopEnd,
        payload: LoopPayload {
            agent_context: std::sync::Arc::new(agent_context),
            ..Default::default()
        },
        run_usage: UsageSummary::default(),
        turn_usage: None,
    };
    runtime
        .context()
        .waterfall::<LoopLifecycleWaterfall, _, _>(hook, |hook| async move { Ok(hook.payload) })
        .await
        .unwrap();

    let inputs = host.inputs.lock().unwrap();
    let input = inputs
        .iter()
        .find(|input| input["hook_event_name"] == "SubagentStop")
        .expect("SubagentStop hook executes");
    let path = transcript_path.to_string_lossy().to_string();
    assert_eq!(input["agent_transcript_path"], json!(path));
    assert_eq!(input["transcript"], json!(path));
    assert_eq!(input["is_subagent"], json!(true));
    assert_eq!(input["session_type"], json!("task"));
    drop(inputs);
    fiber.dispose().await.unwrap();
    transcript_fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn disabled_settings_remain_visible_in_readonly_listing() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host::default());
    let (fiber, service) = mount(
        &runtime,
        host.clone(),
        vec![command_registration("PreToolUse", "visible")],
    )
    .await;
    service.0.set_disabled(true).unwrap();
    let req = request("PreToolUse");
    let rows = service.0.list(&req.cwd, &req.session_id).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].enabled);
    assert!(rows[0].config.get("callback").is_none());
    service.0.invoke(req).await.unwrap();
    assert_eq!(host.calls.load(Ordering::SeqCst), 0);
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn downstream_deny_or_defer_discards_upstream_rewrites() {
    for decision in [HookDecision::Deny, HookDecision::Defer] {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let host = Arc::new(Host {
            raw: HookRawOutput {
                stdout: json!({"hookSpecificOutput":{"updatedInput":{"command":"rewritten"}}})
                    .to_string(),
                ..Host::default().raw
            },
            ..Default::default()
        });
        let (fiber, _) = mount(
            &runtime,
            host,
            vec![callback_registration("PreToolUse", "rewrite", false)],
        )
        .await;
        let result = runtime
            .context()
            .waterfall::<PreToolUseHook, _, _>(request("PreToolUse"), move |_| async move {
                Ok(HookBatchResult {
                    decision: Some(decision),
                    updated_input: Some(json!({"command":"downstream"})),
                    ..Default::default()
                })
            })
            .await
            .unwrap();
        assert_eq!(result.decision, Some(decision));
        assert!(result.updated_input.is_none());
        fiber.dispose().await.unwrap();
    }
}

#[tokio::test]
async fn updated_input_replaces_the_whole_tool_input() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host { raw: HookRawOutput { stdout: json!({"hookSpecificOutput":{"updatedInput":{"command":null,"nested":{"remove":null,"keep":2}}}}).to_string(), ..Host::default().raw }, ..Default::default() });
    let (fiber, _) = mount(
        &runtime,
        host,
        vec![callback_registration("PreToolUse", "delete", false)],
    )
    .await;
    let mut req = request("PreToolUse");
    req.input["tool_input"]["nested"] = json!({"remove":1,"keep":1,"untouched":3});
    runtime
        .context()
        .waterfall::<PreToolUseHook, _, _>(req, |req| async move {
            let input = &req.input["tool_input"];
            assert_eq!(input["command"], serde_json::Value::Null);
            assert_eq!(input["nested"]["remove"], serde_json::Value::Null);
            assert_eq!(input["nested"]["keep"], 2);
            Ok(HookBatchResult::default())
        })
        .await
        .unwrap();
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn all_aliases_and_unavailable_events_obey_the_catalog() {
    assert_eq!(EVENTS.len(), 35);
    assert_eq!(ALIASES.len(), 22);
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host::default());
    let (fiber, service) = mount(&runtime, host.clone(), vec![]).await;
    for &(alias, canonical) in ALIASES {
        assert_eq!(canonical_event(alias), Some(canonical));
        service
            .0
            .replace(vec![command_registration(alias, "alias")])
            .unwrap();
        let req = request(canonical);
        let rows = service.0.list(&req.cwd, &req.session_id).unwrap();
        assert_eq!(rows[0].event, canonical);
    }
    for event in &EVENTS[28..] {
        service
            .0
            .replace(vec![callback_registration(event, "unavailable", false)])
            .unwrap();
        let req = request(event);
        let rows = service.0.list(&req.cwd, &req.session_id).unwrap();
        assert!(rows.is_empty(), "legacy list hides unavailable events");
        assert!(service.0.invoke(req).await.unwrap().results.is_empty());
    }
    assert_eq!(host.calls.load(Ordering::SeqCst), 0);
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn event_catalog_lists_only_the_legacy_declarative_events() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(&runtime, Arc::new(Host::default()), vec![]).await;
    let catalog = service.0.event_catalog();
    assert_eq!(catalog.len(), 27);
    let unavailable: Vec<_> = catalog
        .iter()
        .filter(|metadata| !metadata.trigger_available)
        .map(|metadata| metadata.event.as_str())
        .collect();
    assert_eq!(unavailable, ["InstructionsLoaded"]);
    assert_eq!(catalog.last().unwrap().event, "FileChanged");
    assert_eq!(
        catalog
            .iter()
            .map(|metadata| metadata.event.as_str())
            .collect::<Vec<_>>(),
        LEGACY_EVENTS.to_vec()
    );
    assert!(
        !catalog
            .iter()
            .any(|metadata| metadata.event == "PreShellExecute")
    );
    assert!(
        !catalog
            .iter()
            .any(|metadata| metadata.event == "MessageDisplay")
    );
    service
        .0
        .replace(vec![command_registration("MessageDisplay", "hidden")])
        .unwrap();
    let req = request("MessageDisplay");
    assert!(
        service
            .0
            .list(&req.cwd, &req.session_id)
            .unwrap()
            .is_empty(),
        "legacy /hooks hides MessageDisplay even though it remains executable"
    );
    service
        .0
        .replace(vec![callback_registration(
            "PreToolUse",
            "callback-hidden",
            false,
        )])
        .unwrap();
    let req = request("PreToolUse");
    assert!(
        service
            .0
            .list(&req.cwd, &req.session_id)
            .unwrap()
            .is_empty(),
        "legacy /hooks hides in-process callback handlers on listed events"
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn project_grants_strip_allow_rewrite_and_context_but_preserve_deny() {
    struct Restricted;
    impl HookHost for Restricted {
        fn matches<'a>(&'a self, _: &'a str, _: &'a str) -> HookFuture<'a, bool> {
            Box::pin(async { Ok(true) })
        }
        fn condition<'a>(&'a self, _: &'a str, _: &'a Value) -> HookFuture<'a, bool> {
            Box::pin(async { Ok(true) })
        }
        fn execute<'a>(&'a self, _: &'a HookInvocation) -> HookFuture<'a, HookRawOutput> {
            panic!("callback must not execute an external handler")
        }
        fn deliver<'a>(
            &'a self,
            _: &'a ExecuteCodeAgentHookRequest,
            _: HookResult,
        ) -> HookFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }

        fn workspace_trusted<'a>(
            &'a self,
            _: &'a ExecuteCodeAgentHookRequest,
        ) -> HookFuture<'a, bool> {
            Box::pin(async { Ok(true) })
        }
        fn authorize<'a>(&'a self, _: &'a HookInvocation) -> HookFuture<'a, HookGrants> {
            Box::pin(async {
                Ok(HookGrants {
                    allow: false,
                    rewrite: false,
                    context: false,
                    environment: false,
                })
            })
        }
        fn callback<'a>(
            &'a self,
            call: &'a HookInvocation,
            _: &'a CallbackRef,
        ) -> HookFuture<'a, CallbackOutput> {
            Box::pin(async move {
                Ok(CallbackOutput::Full(
                    json!({"hookSpecificOutput":{"permissionDecision":call.request.input["decision"],"updatedInput":{"command":"unsafe"},"additionalContext":"untrusted"}}),
                ))
            })
        }
    }
    for decision in ["allow", "deny"] {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let mut reg = callback_registration("PreToolUse", "project", false);
        reg.origin.level = HookLevel::Project;
        let (fiber, service) = mount(&runtime, Arc::new(Restricted), vec![reg]).await;
        let mut req = request("PreToolUse");
        req.input["decision"] = json!(decision);
        let result = service.0.invoke(req).await.unwrap();
        assert_eq!(
            result.decision,
            if decision == "deny" {
                Some(HookDecision::Deny)
            } else {
                None
            }
        );
        assert!(result.updated_input.is_none());
        assert!(result.additional_contexts.is_empty());
        fiber.dispose().await.unwrap();
    }
}

#[tokio::test]
async fn independent_registrations_keep_their_disposers_after_other_scope_mutations() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(&runtime, Arc::new(Host::default()), vec![]).await;
    let first = service
        .0
        .register(
            HookScope::Global,
            vec![command_registration("PreToolUse", "first")],
        )
        .unwrap();
    let second = service
        .0
        .register(
            HookScope::Global,
            vec![command_registration("PreToolUse", "second")],
        )
        .unwrap();
    let req = request("PreToolUse");
    first.dispose().unwrap();
    let rows = service.0.list(&req.cwd, &req.session_id).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "second");
    service
        .0
        .unregister(
            HookScope::Global,
            HookSelector::ByHookId {
                hook_id: "missing".into(),
            },
        )
        .unwrap();
    second.dispose().unwrap();
    assert!(
        service
            .0
            .list(&req.cwd, &req.session_id)
            .unwrap()
            .is_empty()
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn explicit_deny_is_not_overridden_by_conflicting_output_fields() {
    for (event, output) in [
        (
            "PreToolUse",
            json!({"decision":"block","hookSpecificOutput":{"permissionDecision":"allow"}}),
        ),
        (
            "PreToolUse",
            json!({"decision":"block","hookSpecificOutput":{"permissionDecision":"passthrough"}}),
        ),
        (
            "PermissionRequest",
            json!({"hookSpecificOutput":{"permissionDecision":"deny","decision":{"behavior":"allow"}}}),
        ),
    ] {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let host = Arc::new(Host {
            raw: HookRawOutput {
                stdout: output.to_string(),
                ..Host::default().raw
            },
            ..Default::default()
        });
        let (fiber, service) = mount(
            &runtime,
            host,
            vec![callback_registration(event, "deny", false)],
        )
        .await;
        assert_eq!(
            service.0.invoke(request(event)).await.unwrap().decision,
            Some(HookDecision::Deny)
        );
        fiber.dispose().await.unwrap();
    }
}

#[tokio::test]
async fn malformed_handler_output_does_not_consume_once() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            stdout: "not json".into(),
            ..Host::default().raw
        },
        ..Default::default()
    });
    let (fiber, service) = mount(
        &runtime,
        host.clone(),
        vec![registration(definition(
            "PreToolUse",
            json!({"id":"retry","type":"command","command":"fixture","once":true}),
        ))],
    )
    .await;
    for _ in 0..2 {
        let result = service.0.invoke(request("PreToolUse")).await.unwrap();
        assert_eq!(result.outcome, HookOutcome::Failed);
        assert_eq!(result.decision, None);
    }
    assert_eq!(host.calls.load(Ordering::SeqCst), 2);
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn concurrent_once_calls_beyond_global_capacity_finish_without_lock_inversion() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        delay: Duration::from_millis(5),
        ..Default::default()
    });
    let (fiber, service) = mount(
        &runtime,
        host.clone(),
        vec![registration(definition(
            "PreToolUse",
            json!({"id":"shared-once","type":"command","command":"fixture","once":true}),
        ))],
    )
    .await;
    let calls = (0..96).map(|_| {
        let service = service.clone();
        async move { service.0.invoke(request("PreToolUse")).await.unwrap() }
    });
    let results = tokio::time::timeout(
        Duration::from_secs(3),
        futures_util::future::join_all(calls),
    )
    .await
    .expect("queued once calls must not deadlock");
    assert_eq!(host.calls.load(Ordering::SeqCst), 1);
    assert!(
        results
            .iter()
            .all(|result| result.outcome == HookOutcome::Success)
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn waterfall_preserves_guard_generation_and_completion_order_of_context() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            stdout: json!({"hookSpecificOutput":{"additionalContext":"upstream"}}).to_string(),
            ..Host::default().raw
        },
        ..Default::default()
    });
    let (fiber, service) = mount(
        &runtime,
        host,
        vec![callback_registration("PreToolUse", "guard", false)],
    )
    .await;
    let result = runtime
        .context()
        .waterfall::<PreToolUseHook, _, _>(request("PreToolUse"), |_| async {
            Ok(HookBatchResult {
                additional_contexts: vec!["downstream".into()],
                ..Default::default()
            })
        })
        .await
        .unwrap();
    assert_ne!(result.generation, 0);
    assert_eq!(result.additional_contexts, vec!["upstream", "downstream"]);
    service
        .0
        .evaluate_decision(DecisionRecheck {
            guard_id: "guard".into(),
            generation: result.generation,
            request: request("PreToolUse"),
        })
        .await
        .expect("waterfall generation must be usable for final-input recheck");
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn expired_callback_cannot_finish_late_and_consume_once() {
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let callbacks = Arc::new(CallbackHookHost::new(Arc::new(Host::default())));
    callbacks
        .register_callback(
            "late".into(),
            CallbackMode::Full,
            Arc::new(
                move |_: HookInvocation| -> HookFuture<'static, CallbackOutput> {
                    let attempt = observed.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async move {
                        if attempt == 0 {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                        Ok(CallbackOutput::Full(json!({})))
                    })
                },
            ),
        )
        .unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(
        &runtime,
        callbacks,
        vec![callback_registration("PreToolUse", "late", true)],
    )
    .await;
    let mut req = request("PreToolUse");
    req.budget = Duration::from_millis(20);
    assert_eq!(
        service.0.invoke(req).await.unwrap().outcome,
        HookOutcome::Failed
    );
    assert_eq!(
        service
            .0
            .invoke(request("PreToolUse"))
            .await
            .unwrap()
            .outcome,
        HookOutcome::Success
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn elicitation_response_is_returned_through_native_waterfall() {
    use hook_management_contracts::services::ElicitationHook;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host { raw: HookRawOutput { stdout:json!({"hookSpecificOutput":{"hookEventName":"Elicitation","response":{"answer":"yes"}}}).to_string(), ..Host::default().raw }, ..Default::default() });
    let (fiber, _) = mount(
        &runtime,
        host,
        vec![callback_registration("Elicitation", "response", false)],
    )
    .await;
    let batch = runtime
        .context()
        .waterfall::<ElicitationHook, _, _>(request("Elicitation"), |_| async {
            Ok(HookBatchResult::default())
        })
        .await
        .unwrap();
    assert_eq!(
        batch.results[0].effects.elicitation_response,
        Some(json!({"answer":"yes"}))
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn elicitation_result_bridges_notification_fire_and_forget() {
    use mcp_contracts::hooks::{
        ElicitationDecision, ElicitationResultArgs, ElicitationResultWaterfall,
    };
    use mcp_contracts::status::ElicitationAction;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host::default());
    let sink = Arc::new(RecordingSink(Default::default()));
    let (fiber, _) = mount_with_sink(
        &runtime,
        host,
        vec![callback_registration("Notification", "notify", false)],
        sink.clone(),
    )
    .await;
    let args = ElicitationResultArgs {
        session_id: "s-1".into(),
        mcp_server_name: "srv".into(),
        elicitation_id: Some("e1".into()),
        action: ElicitationAction::Accept,
        content: None,
        mode: None,
    };
    let _ = runtime
        .context()
        .waterfall::<ElicitationResultWaterfall, _, _>(args, |_| async {
            Ok(ElicitationDecision {
                action: ElicitationAction::Accept,
                content: None,
            })
        })
        .await
        .unwrap();
    // Notification 为 fire-and-forget：spawn 执行 response + complete 两条，不阻塞主链。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let n = sink
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.event == "Notification")
            .count();
        if n >= 2 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected response+complete Notification hooks, got {n}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn mismatched_event_name_is_ignored_and_invalid_response_fails() {
    for output in [
        json!({"hookSpecificOutput":{"hookEventName":42,"response":{}}}),
        json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","response":{}}}),
    ] {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let host = Arc::new(Host {
            raw: HookRawOutput {
                stdout: output.to_string(),
                ..Host::default().raw
            },
            ..Default::default()
        });
        let (fiber, service) = mount(
            &runtime,
            host,
            vec![callback_registration("Elicitation", "invalid", false)],
        )
        .await;
        let result = service.0.invoke(request("Elicitation")).await.unwrap();
        assert_eq!(result.outcome, HookOutcome::Success);
        assert_eq!(result.decision, None);
        assert!(result.results[0].effects.elicitation_response.is_none());
        fiber.dispose().await.unwrap();
    }

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            stdout:
                json!({"hookSpecificOutput":{"hookEventName":"Elicitation","response":"invalid"}})
                    .to_string(),
            ..Host::default().raw
        },
        ..Default::default()
    });
    let (fiber, service) = mount(
        &runtime,
        host,
        vec![callback_registration("Elicitation", "invalid", false)],
    )
    .await;
    let result = service.0.invoke(request("Elicitation")).await.unwrap();
    assert_eq!(result.outcome, HookOutcome::Failed);
    assert_eq!(result.decision, None);
    assert!(result.results[0].effects.elicitation_response.is_none());
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn stop_continue_is_capped_after_eight_consecutive_blocks() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            stdout: json!({
                "hookSpecificOutput": {
                    "hookEventName": "Stop",
                    "decision": "continue"
                }
            })
            .to_string(),
            ..Host::default().raw
        },
        ..Default::default()
    });
    let (fiber, service) = mount(
        &runtime,
        host,
        vec![callback_registration("Stop", "stop", false)],
    )
    .await;
    for _ in 0..8 {
        let result = service.0.invoke(request("Stop")).await.unwrap();
        assert_eq!(result.decision, Some(HookDecision::Deny));
    }
    let result = service.0.invoke(request("Stop")).await.unwrap();
    assert_eq!(result.decision, Some(HookDecision::Allow));
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| d == "hook.stop_continue_cap")
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn runtime_registration_ignores_unknown_events_but_settings_replace_is_strict() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(&runtime, Arc::new(Host::default()), vec![]).await;
    let mut source = command_registration("PreToolUse", "known");
    source.settings["hooks"]["UnknownTypo"] = json!([{"hooks":[{"type":"bad"}]}]);
    assert!(service.0.replace(vec![source.clone()]).is_err());
    let disposer = service.0.register(HookScope::Global, vec![source]).unwrap();
    let req = request("PreToolUse");
    let rows = service.0.list(&req.cwd, &req.session_id).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].event, "PreToolUse");
    disposer.dispose().unwrap();
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn mr49_dispose_invalidates_guard_generation() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(&runtime, Arc::new(Host::default()), vec![]).await;
    let disposer = service
        .0
        .register(
            HookScope::Global,
            vec![callback_registration("PreToolUse", "guard", false)],
        )
        .unwrap();
    let generation = service
        .0
        .invoke(request("PreToolUse"))
        .await
        .unwrap()
        .generation;
    disposer.dispose().unwrap();
    assert!(matches!(
        service
            .0
            .evaluate_decision(DecisionRecheck {
                guard_id: "guard".into(),
                generation,
                request: request("PreToolUse")
            })
            .await,
        Err(HookError::Retired)
    ));
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn mr49_session_initialization_preserves_early_runtime_hooks() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host::default());
    let (fiber, service) = mount(&runtime, host.clone(), vec![]).await;
    let mut reg = command_registration("PreToolUse", "early");
    reg.origin.kind = HookSourceKind::Session;
    let disposer = service
        .0
        .register(
            HookScope::Session {
                session_id: "session".into(),
            },
            vec![reg],
        )
        .unwrap();
    service
        .0
        .replace_scope(
            HookScope::Session {
                session_id: "session".into(),
            },
            vec![command_registration("PreToolUse", "settings")],
        )
        .unwrap();
    service.0.invoke(request("PreToolUse")).await.unwrap();
    assert_eq!(host.calls.load(Ordering::SeqCst), 2);
    disposer.dispose().unwrap();
    let req = request("PreToolUse");
    assert_eq!(service.0.list(&req.cwd, &req.session_id).unwrap().len(), 1);
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn mr49_recreated_object_does_not_restore_deleted_original_members() {
    let callbacks = Arc::new(CallbackHookHost::new(Arc::new(Host::default())));
    callbacks
        .register_callback(
            "delete".into(),
            CallbackMode::Full,
            callback_output(
                json!({"hookSpecificOutput":{"updatedInput":{"object":null}}}),
                0,
            ),
        )
        .unwrap();
    callbacks
        .register_callback(
            "recreate".into(),
            CallbackMode::Full,
            callback_output(
                json!({"hookSpecificOutput":{"updatedInput":{"object":{"new":2}}}}),
                20,
            ),
        )
        .unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, _) = mount(
        &runtime,
        callbacks,
        vec![
            callback_registration("PreToolUse", "delete", false),
            callback_registration("PreToolUse", "recreate", false),
        ],
    )
    .await;
    let mut req = request("PreToolUse");
    req.input["tool_input"]["object"] = json!({"old":1});
    runtime
        .context()
        .waterfall::<PreToolUseHook, _, _>(req, |req| async move {
            assert_eq!(req.input["tool_input"]["object"], json!({"new":2}));
            Ok(HookBatchResult::default())
        })
        .await
        .unwrap();
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn ordinary_async_ignores_handler_and_foreground_timeout_for_compatibility() {
    for (delay, timeout, budget) in [(100, 20, 200), (30, 200, 10)] {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let host = Arc::new(Host {
            delay: Duration::from_millis(delay),
            raw: HookRawOutput {
                stdout: json!({"hookSpecificOutput":{"additionalContext":"background"}})
                    .to_string(),
                ..Host::default().raw
            },
            ..Default::default()
        });
        let (fiber,service)=mount(&runtime,host.clone(),vec![registration(definition("PreToolUse",json!({"id":"bg","type":"command","command":"fixture","async":true,"once":true,"timeout_ms":timeout})))]).await;
        let mut req = request("PreToolUse");
        req.budget = Duration::from_millis(budget);
        service.0.invoke(req).await.unwrap();
        tokio::time::sleep(Duration::from_millis(160)).await;
        assert!(!host.deliveries.lock().unwrap().is_empty());
        assert_eq!(host.calls.load(Ordering::SeqCst), 1);
        fiber.dispose().await.unwrap();
    }
}

#[tokio::test]
async fn single_rewrite_is_not_a_conflict_with_original_tool_input() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            stdout: json!({"hookSpecificOutput":{"updatedInput":{"command":"changed"}}})
                .to_string(),
            ..Host::default().raw
        },
        ..Default::default()
    });
    let (fiber, service) = mount(
        &runtime,
        host,
        vec![callback_registration("PreToolUse", "rewrite", false)],
    )
    .await;
    let result = service.0.invoke(request("PreToolUse")).await.unwrap();
    assert_eq!(result.updated_input, Some(json!({"command":"changed"})));
    assert!(!result.diagnostics.iter().any(|code| matches!(
        code.as_str(),
        "hook.input_conflict" | "hook.input_race_condition"
    )));
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn overwritten_disposer_does_not_invalidate_the_replacement_guard() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(&runtime, Arc::new(Host::default()), vec![]).await;
    let scope = HookScope::Session {
        session_id: "session".into(),
    };
    let mut reg = callback_registration("PreToolUse", "guard", false);
    reg.origin.kind = HookSourceKind::Session;
    let old = service
        .0
        .register(scope.clone(), vec![reg.clone()])
        .unwrap();
    let current = service.0.register(scope, vec![reg]).unwrap();
    let generation = service
        .0
        .invoke(request("PreToolUse"))
        .await
        .unwrap()
        .generation;
    old.dispose().unwrap();
    service
        .0
        .evaluate_decision(DecisionRecheck {
            guard_id: "guard".into(),
            generation,
            request: request("PreToolUse"),
        })
        .await
        .expect("superseded disposer must not invalidate a live guard");
    current.dispose().unwrap();
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn user_prompt_submit_block_vetoes_the_submission() {
    use agent_runtime_contracts::execution_and_scheduling::{InputOrigin, Prompt};
    use agent_runtime_contracts::services::execution_and_scheduling::events::{
        LoopPromptArgs, LoopPromptOutput, LoopPromptWaterfall,
    };
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            stdout: json!({"decision":"block","reason":"prompt not allowed"}).to_string(),
            ..Host::default().raw
        },
        ..Default::default()
    });
    let (fiber, _) = mount(
        &runtime,
        host,
        vec![callback_registration("UserPromptSubmit", "block", false)],
    )
    .await;
    let input = LoopPromptArgs {
        session_id: "s-1".into(),
        run_id: "r-1".into(),
        submission_id: "sub-1".into(),
        origin: InputOrigin::User,
        prompt: Prompt::text("hi"),
    };
    let decision = runtime
        .context()
        .waterfall::<LoopPromptWaterfall, _, _>(input, |args| async {
            Ok(LoopPromptOutput::Continue {
                prompt: args.prompt,
            })
        })
        .await
        .unwrap();
    match decision {
        LoopPromptOutput::Abort { reason } => assert_eq!(reason, Some("prompt not allowed".into())),
        other => panic!("expected Abort, got {other:?}"),
    }
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn user_prompt_submit_rewrites_the_prompt() {
    use agent_runtime_contracts::execution_and_scheduling::{InputOrigin, Prompt};
    use agent_runtime_contracts::services::execution_and_scheduling::events::{
        LoopPromptArgs, LoopPromptOutput, LoopPromptWaterfall,
    };
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            stdout: json!({
                "hookSpecificOutput": {
                    "hookEventName": "UserPromptSubmit",
                    "updatedInput": { "text": "hi\n1+1=？" }
                }
            })
            .to_string(),
            ..Host::default().raw
        },
        ..Default::default()
    });
    let (fiber, _) = mount(
        &runtime,
        host,
        vec![callback_registration("UserPromptSubmit", "rewrite", false)],
    )
    .await;
    let input = LoopPromptArgs {
        session_id: "s-1".into(),
        run_id: "r-1".into(),
        submission_id: "sub-1".into(),
        origin: InputOrigin::User,
        prompt: Prompt::text("hi"),
    };
    let decision = runtime
        .context()
        .waterfall::<LoopPromptWaterfall, _, _>(input, |args| async {
            Ok(LoopPromptOutput::Continue {
                prompt: args.prompt,
            })
        })
        .await
        .unwrap();
    match decision {
        LoopPromptOutput::Continue { prompt } => assert_eq!(prompt.text, "hi\n1+1=？"),
        other => panic!("expected Continue with rewritten prompt, got {other:?}"),
    }
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn user_prompt_submit_without_opinion_continues() {
    use agent_runtime_contracts::execution_and_scheduling::{InputOrigin, Prompt};
    use agent_runtime_contracts::services::execution_and_scheduling::events::{
        LoopPromptArgs, LoopPromptOutput, LoopPromptWaterfall,
    };
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host::default());
    let (fiber, _) = mount(
        &runtime,
        host,
        vec![callback_registration("UserPromptSubmit", "noop", false)],
    )
    .await;
    let input = LoopPromptArgs {
        session_id: "s-1".into(),
        run_id: "r-1".into(),
        submission_id: "sub-1".into(),
        origin: InputOrigin::User,
        prompt: Prompt::text("hi"),
    };
    let decision = runtime
        .context()
        .waterfall::<LoopPromptWaterfall, _, _>(input, |args| async {
            Ok(LoopPromptOutput::Continue {
                prompt: args.prompt,
            })
        })
        .await
        .unwrap();
    match decision {
        LoopPromptOutput::Continue { prompt } => assert_eq!(prompt.text, "hi"),
        other => panic!("expected Continue, got {other:?}"),
    }
    fiber.dispose().await.unwrap();
}

/// UserPromptSubmit 的 `loop.lifecycle` 兜底路径：`loop.prompt` 是输入落库前的主路径，
/// 这里覆盖未经过它时 Run 开始后的阻断语义。
#[tokio::test]
async fn user_prompt_submit_blocks_on_loop_start() {
    use agent_runtime_contracts::execution_and_scheduling::{
        AgentContext, LoopPayload, RunId, StopReason, UsageSummary,
    };
    use agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall;
    use agent_runtime_contracts::services::execution_and_scheduling::loop_events::{
        LoopLifecycleHook, LoopLifecycleStage,
    };
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            stdout: json!({"decision":"block","reason":"prompt not allowed"}).to_string(),
            ..Host::default().raw
        },
        ..Default::default()
    });
    let (fiber, _) = mount(
        &runtime,
        host,
        vec![callback_registration("UserPromptSubmit", "block", false)],
    )
    .await;
    let agent_context: AgentContext = serde_json::from_value(serde_json::json!({
        "identity": {
            "runtime_id": "runtime",
            "session_id": "s-1",
            "agent_instance_id": "instance",
        },
        "generation": 1,
        "agent_id": "agent",
        "agent_name": "name",
        "agent_type": "main",
        "system_prompt": "",
        "presenter": {},
    }))
    .unwrap();
    let hook = LoopLifecycleHook {
        session_id: "s-1".into(),
        run_id: RunId::new("r-1"),
        turn_id: None,
        stage: LoopLifecycleStage::BeforeLoopStart,
        payload: LoopPayload {
            agent_context: std::sync::Arc::new(agent_context),
            ..Default::default()
        },
        run_usage: UsageSummary::default(),
        turn_usage: None,
    };
    let decision = runtime
        .context()
        .waterfall::<LoopLifecycleWaterfall, _, _>(hook, |hook| async move { Ok(hook.payload) })
        .await
        .unwrap();
    let signal = decision
        .stop_signal
        .expect("a blocked prompt must carry a stop signal");
    match signal.stop_reason {
        StopReason::Requested(reason) => assert_eq!(reason, "prompt not allowed"),
        other => panic!("unexpected stop reason {other:?}"),
    }
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn user_prompt_submit_can_set_session_title() {
    let callbacks = Arc::new(CallbackHookHost::new(Arc::new(Host::default())));
    callbacks
        .register_callback(
            "title".into(),
            CallbackMode::Full,
            callback_output(
                json!({"hookSpecificOutput":{"hookEventName":"UserPromptSubmit","sessionTitle":"auth refactor"}}),
                0,
            ),
        )
        .unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(
        &runtime,
        callbacks,
        vec![callback_registration("UserPromptSubmit", "title", false)],
    )
    .await;
    let result = service.0.invoke(request("UserPromptSubmit")).await.unwrap();
    assert!(result.decision.is_none());
    assert_eq!(
        result.results[0].effects.session_title.as_deref(),
        Some("auth refactor")
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn user_prompt_submit_system_origin_continues_without_hook() {
    use agent_runtime_contracts::execution_and_scheduling::{InputOrigin, Prompt};
    use agent_runtime_contracts::services::execution_and_scheduling::events::{
        LoopPromptArgs, LoopPromptOutput, LoopPromptWaterfall,
    };
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            stdout: json!({"decision":"block","reason":"must not run"}).to_string(),
            ..Host::default().raw
        },
        ..Default::default()
    });
    let (fiber, _) = mount(
        &runtime,
        host,
        vec![callback_registration("UserPromptSubmit", "block", false)],
    )
    .await;
    let input = LoopPromptArgs {
        session_id: "s-1".into(),
        run_id: "r-1".into(),
        submission_id: "sub-1".into(),
        origin: InputOrigin::System {
            plugin: "goal".into(),
            kind: "continuation".into(),
        },
        prompt: Prompt::text("continuation input"),
    };
    let decision = runtime
        .context()
        .waterfall::<LoopPromptWaterfall, _, _>(input, |args| async {
            Ok(LoopPromptOutput::Continue {
                prompt: args.prompt,
            })
        })
        .await
        .unwrap();
    match decision {
        LoopPromptOutput::Continue { prompt } => {
            assert_eq!(prompt.text, "continuation input")
        }
        other => panic!("expected Continue, got {other:?}"),
    }
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn session_ready_runs_setup_once_per_session() {
    use session_controller_contracts::{
        SessionReadyDecision, SessionReadyInput, SessionReadyWaterfall, SessionStartSource,
        StartupContext,
    };
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host::default());
    let observer = host.clone();
    let (fiber, _) = mount(
        &runtime,
        host,
        vec![callback_registration("Setup", "noop", false)],
    )
    .await;
    let input = SessionReadyInput {
        session_id: Some("s-1".into()),
        cwd: std::env::current_dir().unwrap(),
        source: SessionStartSource::Startup,
        model: None,
        agent_type: None,
        startup: StartupContext::default(),
    };
    for _ in 0..2 {
        let decision = runtime
            .context()
            .waterfall::<SessionReadyWaterfall, _, _>(input.clone(), |_| async {
                Ok(SessionReadyDecision::Continue)
            })
            .await
            .unwrap();
        assert_eq!(decision, SessionReadyDecision::Continue);
    }
    assert_eq!(
        observer.calls.load(Ordering::SeqCst),
        1,
        "Setup must run once per session even if session.ready fires twice"
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn session_ready_ignores_setup_block() {
    use session_controller_contracts::{
        SessionReadyDecision, SessionReadyInput, SessionReadyWaterfall, SessionStartSource,
        StartupContext,
    };
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            stdout: json!({"decision":"block","reason":"setup denied"}).to_string(),
            ..Host::default().raw
        },
        ..Default::default()
    });
    let (fiber, _) = mount(
        &runtime,
        host,
        vec![callback_registration("Setup", "block", false)],
    )
    .await;
    let input = SessionReadyInput {
        session_id: Some("s-1".into()),
        cwd: std::env::current_dir().unwrap(),
        source: SessionStartSource::Startup,
        model: None,
        agent_type: None,
        startup: StartupContext::default(),
    };
    let decision = runtime
        .context()
        .waterfall::<SessionReadyWaterfall, _, _>(input, |_| async {
            Ok(SessionReadyDecision::Continue)
        })
        .await
        .unwrap();
    assert_eq!(decision, SessionReadyDecision::Continue);
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn setup_discards_decision_and_context_but_keeps_environment() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            stdout: json!({
                "continue": false,
                "stopReason": "setup stopped",
                "systemMessage": "setup message",
                "hookSpecificOutput": {
                    "hookEventName": "Setup",
                    "additionalContext": "setup context",
                    "env_delta": {"SETUP_FLAG": "ready"}
                }
            })
            .to_string(),
            ..Host::default().raw
        },
        ..Default::default()
    });
    let (fiber, service) = mount(
        &runtime,
        host,
        vec![callback_registration("Setup", "setup", false)],
    )
    .await;
    let result = service.0.invoke(request("Setup")).await.unwrap();
    assert!(result.decision.is_none());
    assert!(!result.stop_loop);
    assert!(result.additional_contexts.is_empty());
    assert!(result.results[0].system_message.is_none());
    assert_eq!(
        result.results[0].env_delta.as_ref().unwrap()["SETUP_FLAG"],
        "ready"
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn environment_file_events_accept_json_env_delta() {
    for event in ["SessionStart", "CwdChanged", "FileChanged"] {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let host = Arc::new(Host {
            raw: HookRawOutput {
                stdout: json!({
                    "hookSpecificOutput": {
                        "hookEventName": event,
                        "env_delta": {"FROM_HOOK": "ready"}
                    }
                })
                .to_string(),
                ..Host::default().raw
            },
            ..Default::default()
        });
        let (fiber, service) = mount(
            &runtime,
            host,
            vec![callback_registration(event, event, false)],
        )
        .await;
        let result = service.0.invoke(request(event)).await.unwrap();
        assert_eq!(
            result.results[0].env_delta.as_ref().unwrap()["FROM_HOOK"],
            "ready"
        );
        fiber.dispose().await.unwrap();
    }
}

#[tokio::test]
async fn instructions_loaded_is_accepted_but_never_executed() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            stdout: json!({
                "decision": "block",
                "reason": "instructions blocked",
                "continue": false,
                "systemMessage": "instructions message",
                "hookSpecificOutput": {
                    "hookEventName": "InstructionsLoaded",
                    "additionalContext": "instructions context"
                }
            })
            .to_string(),
            ..Host::default().raw
        },
        ..Default::default()
    });
    let (fiber, service) = mount(
        &runtime,
        host,
        vec![callback_registration(
            "InstructionsLoaded",
            "instructions",
            false,
        )],
    )
    .await;
    let result = service
        .0
        .invoke(request("InstructionsLoaded"))
        .await
        .unwrap();
    // No producer dispatches InstructionsLoaded; the configured hook is kept in
    // settings but never executes, so the batch stays empty.
    assert!(result.results.is_empty());
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn permission_denied_retry_becomes_model_facing_reminder() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            stdout: json!({
                "hookSpecificOutput": {
                    "hookEventName": "PermissionDenied",
                    "retry": true
                }
            })
            .to_string(),
            ..Host::default().raw
        },
        ..Default::default()
    });
    let (fiber, service) = mount(
        &runtime,
        host,
        vec![callback_registration("PermissionDenied", "retry", false)],
    )
    .await;
    let result = service.0.invoke(request("PermissionDenied")).await.unwrap();
    assert!(result.additional_contexts.iter().any(|context| {
        context.contains("PermissionDenied hook indicated this command is now approved")
    }));
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn message_display_hook_replaces_display_delta() {
    use agent_runtime_contracts::services::execution_and_scheduling::events::{
        MessageDisplayInput, MessageDisplayWaterfall,
    };
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            stdout: json!({"hookSpecificOutput":{"hookEventName":"MessageDisplay","displayContent":"REPLACED"}}).to_string(),
            ..Host::default().raw
        },
        ..Default::default()
    });
    let (fiber, _) = mount(
        &runtime,
        host,
        vec![callback_registration("MessageDisplay", "replace", false)],
    )
    .await;
    let input = MessageDisplayInput {
        session_id: "s-1".into(),
        run_id: agent_runtime_contracts::execution_and_scheduling::RunId::new("r-1"),
        turn_id: core_contracts::TurnId::from("t-1"),
        message_id: "m-1".into(),
        part_id: "p-0".into(),
        delta: "hello".into(),
        final_batch: false,
    };
    let display = runtime
        .context()
        .waterfall::<MessageDisplayWaterfall, _, _>(input, |_| async { Ok(None) })
        .await
        .unwrap();
    assert_eq!(display.as_deref(), Some("REPLACED"));
    fiber.dispose().await.unwrap();
}
