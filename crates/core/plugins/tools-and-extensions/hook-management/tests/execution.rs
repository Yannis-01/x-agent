mod support;
use codeagent_plugin_hook_management::{
    capabilities::CapabilityHookHost,
    command::NativeHookHost,
    source::{PinnedHookHost, load_settings_file},
};
use cordis_plugin_sdk::Runtime;
use hook_management_contracts::*;
use serde_json::{Value, json};
use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use support::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[tokio::test]
async fn source_changes_are_rejected_before_execution() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("settings.json");
    let script = dir.path().join("guard.sh");
    std::fs::write(
        &file,
        definition("PreToolUse", json!({"type":"command","command":"fixture"})).to_string(),
    )
    .unwrap();
    std::fs::write(&script, "old").unwrap();
    let (reg, pin) = load_settings_file(
        &file,
        registration(json!({})).origin,
        std::slice::from_ref(&script),
    )
    .unwrap();
    let host = Arc::new(Host::default());
    let pinned = Arc::new(PinnedHookHost::new(host.clone(), vec![pin]).unwrap());
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(&runtime, pinned, vec![reg]).await;
    service.0.execute(request("PreToolUse")).await.unwrap();
    assert_eq!(host.calls.load(Ordering::SeqCst), 1);
    std::fs::write(&script, "changed").unwrap();
    let result = service.0.execute(request("PreToolUse")).await.unwrap();
    assert_eq!(host.calls.load(Ordering::SeqCst), 1);
    assert!(
        result
            .diagnostics
            .iter()
            .any(|s| s.contains("content.changed"))
    );
    fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn native_http_posts_event_json_and_checks_policy() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut input = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = socket.read(&mut buf).await.unwrap();
            assert!(n > 0);
            input.extend_from_slice(&buf[..n]);
            if let Some(pos) = input.windows(4).position(|s| s == b"\r\n\r\n") {
                let header = String::from_utf8_lossy(&input[..pos]).to_ascii_lowercase();
                let length: usize = header
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();
                if input.len() >= pos + 4 + length {
                    let body: Value = serde_json::from_slice(&input[pos + 4..]).unwrap();
                    assert_eq!(body["hook_event_name"], "PreToolUse");
                    break;
                }
            }
        }
        let body=serde_json::to_string_pretty(&json!({"hookSpecificOutput":{"permissionDecision":"deny","permissionDecisionReason":"checked"}})).unwrap();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        socket.write_all(response.as_bytes()).await.unwrap();
    });
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        allow_http: true,
        ..Default::default()
    });
    let (fiber, service) = mount(
        &runtime,
        Arc::new(NativeHookHost::new(host)),
        vec![registration(definition(
            "PreToolUse",
            json!({"type":"http","url":format!("http://{address}/hook")}),
        ))],
    )
    .await;
    assert_eq!(
        service
            .0
            .execute(request("PreToolUse"))
            .await
            .unwrap()
            .decision,
        Some(HookDecision::Deny)
    );
    server.await.unwrap();
    fiber.dispose().await.unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(
        &runtime,
        Arc::new(NativeHookHost::new(Arc::new(Host::default()))),
        vec![registration(definition(
            "PreToolUse",
            json!({"type":"http","url":format!("http://{address}/hook")}),
        ))],
    )
    .await;
    let result = service.0.execute(request("PreToolUse")).await.unwrap();
    assert!(result.diagnostics.iter().any(|s| s.contains("whitelist")));
    fiber.dispose().await.unwrap();
}
struct Capabilities;
impl HookCapabilities for Capabilities {
    fn mcp<'a>(
        &'a self,
        _: &'a HookInvocation,
        _: &'a str,
        _: &'a str,
        input: Value,
    ) -> HookFuture<'a, Value> {
        Box::pin(async move {
            if input.get("error_fixture").and_then(Value::as_bool) == Some(true) {
                return Ok(
                    json!({"isError":true,"content":[{"type":"text","text":"{\"hookSpecificOutput\":{\"permissionDecision\":\"deny\"}}"}]}),
                );
            }
            assert_eq!(input["command"], "echo original");
            Ok(json!({"decision":"block","reason":"mcp"}))
        })
    }
    fn prompt<'a>(
        &'a self,
        _: &'a HookInvocation,
        prompt: String,
        _: Option<String>,
    ) -> HookFuture<'a, Value> {
        Box::pin(async move {
            assert!(prompt.contains("echo original"));
            Ok(json!({"ok":false,"reason":"prompt"}))
        })
    }
    fn readonly_agent<'a>(
        &'a self,
        _: &'a HookInvocation,
        _: String,
        _: Option<String>,
    ) -> HookFuture<'a, Value> {
        Box::pin(async { Ok(json!({"ok":false,"reason":"agent"})) })
    }
}
#[tokio::test]
async fn mcp_prompt_and_readonly_agent_return_normalized_decisions() {
    for handler in [
        json!({"type":"mcp_tool","server":"server","tool":"tool","input":"${tool_input}"}),
        json!({"type":"prompt","prompt":"check $ARGUMENTS"}),
        json!({"type":"agent","prompt":"check"}),
    ] {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let host = Arc::new(CapabilityHookHost::new(
            Arc::new(Host::default()),
            Arc::new(Capabilities),
        ));
        let (fiber, service) = mount(
            &runtime,
            host,
            vec![registration(definition("PreToolUse", handler))],
        )
        .await;
        assert_eq!(
            service
                .0
                .execute(request("PreToolUse"))
                .await
                .unwrap()
                .decision,
            Some(HookDecision::Deny)
        );
        fiber.dispose().await.unwrap();
    }
}
#[tokio::test]
async fn async_rewake_waits_in_noninteractive_mode_without_changing_permission() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            exit_code: 2,
            stderr: "wake up".into(),
            stdout: String::new(),
            environment_script: None,
        },
        ..Default::default()
    });
    let (fiber, service) = mount(
        &runtime,
        host.clone(),
        vec![registration(definition(
            "PreToolUse",
            json!({"type":"command","command":"fixture","async":true,"asyncRewake":true}),
        ))],
    )
    .await;
    let mut req = request("PreToolUse");
    req.non_interactive = true;
    let result = service.0.execute(req).await.unwrap();
    assert_eq!(result.decision, None);
    let notifications = runtime
        .context()
        .service_snapshot::<hook_management_contracts::services::HookNotificationsService>()
        .unwrap();
    let notification = notifications.0.take_next("session").unwrap();
    assert!(notification.wake_session);
    assert_eq!(notification.additional_context.as_deref(), Some("wake up"));
    assert!(notifications.0.take_next("session").is_none());
    assert!(host.deliveries.lock().unwrap().is_empty());
    fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn ending_session_cancels_background_delivery() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host {
        delay: Duration::from_millis(100),
        ..Default::default()
    });
    let (fiber, service) = mount(
        &runtime,
        host.clone(),
        vec![registration(definition(
            "PreToolUse",
            json!({"type":"command","command":"fixture","async":true}),
        ))],
    )
    .await;
    assert!(
        service
            .0
            .execute(request("PreToolUse"))
            .await
            .unwrap()
            .results
            .is_empty()
    );
    service.0.end_session("session").unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(host.deliveries.lock().unwrap().is_empty());
    fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn global_disable_only_affects_settings_and_query_reports_unavailable_events() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host::default());
    let (fiber, service) = mount(
        &runtime,
        host,
        vec![
            registration(definition(
                "PreToolUse",
                json!({"type":"command","command":"fixture"}),
            )),
            registration(definition(
                "PostRewind",
                json!({"type":"command","command":"fixture"}),
            )),
        ],
    )
    .await;
    let list = service
        .0
        .list(&std::env::current_dir().unwrap(), "session")
        .unwrap();
    assert_eq!(list.len(), 1);
    assert!(list[0].trigger_available);
    service.0.set_disabled(true).unwrap();
    let disabled = service
        .0
        .list(&std::env::current_dir().unwrap(), "session")
        .unwrap();
    assert_eq!(disabled.len(), 1);
    assert!(!disabled[0].enabled);
    assert!(
        service
            .0
            .hooks_disabled(&std::env::current_dir().unwrap(), "session")
            .unwrap()
    );
    fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn large_context_artifacts_are_owned_by_session_and_plugin_lifecycle() {
    let text = "文".repeat(12000);
    let host = Arc::new(Host {
        raw: HookRawOutput {
            exit_code: 0,
            stdout: json!({"hookSpecificOutput":{"additionalContext":text}}).to_string(),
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
            json!({"type":"command","command":"fixture"}),
        ))],
    )
    .await;
    let result = service.0.execute(request("PreToolUse")).await.unwrap();
    let path = result.results[0].context_artifact.clone().unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap().chars().count(),
        12000
    );
    assert!(
        result.results[0]
            .additional_context
            .as_ref()
            .unwrap()
            .chars()
            .count()
            < 3000
    );
    service.0.end_session("session").unwrap();
    assert!(!path.exists());
    let mut req = request("PreToolUse");
    req.session_id = "second".into();
    let result = service.0.execute(req).await.unwrap();
    let path = result.results[0].context_artifact.clone().unwrap();
    assert!(path.exists());
    fiber.dispose().await.unwrap();
    assert!(!path.exists());
}

#[tokio::test]
async fn mcp_is_error_never_decodes_embedded_deny() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(CapabilityHookHost::new(
        Arc::new(Host::default()),
        Arc::new(Capabilities),
    ));
    let (fiber, service) = mount(&runtime, host, vec![registration(definition("PreToolUse", json!({"type":"mcp_tool","server":"server","tool":"tool","input":{"error_fixture":true}})))]).await;
    let result = service.0.invoke(request("PreToolUse")).await.unwrap();
    assert_eq!(result.decision, None);
    assert_eq!(result.outcome, HookOutcome::Failed);
    assert!(result.blocking_errors.is_empty());
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn session_end_exit_code_matches_claude_semantics() {
    for (exit_code, expected) in [(1, HookOutcome::Failed), (2, HookOutcome::Success)] {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let host = Arc::new(Host {
            raw: HookRawOutput {
                exit_code,
                stdout: String::new(),
                stderr: "fixture failure".into(),
                environment_script: None,
            },
            ..Default::default()
        });
        let (fiber, service) = mount(
            &runtime,
            host,
            vec![registration(definition(
                "SessionEnd",
                json!({"type":"command","command":"fixture"}),
            ))],
        )
        .await;
        let result = service.0.invoke(request("SessionEnd")).await.unwrap();
        assert_eq!(result.outcome, expected);
        assert_eq!(result.decision, None);
        assert!(result.blocking_errors.is_empty());
        if exit_code == 2 {
            assert_eq!(result.results[0].reason.as_deref(), Some("fixture failure"));
        } else {
            assert!(!result.results[0].succeeded);
        }
        fiber.dispose().await.unwrap();
    }
}

#[tokio::test]
async fn mr49_source_pin_can_bind_an_unbound_settings_source_to_a_session() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let settings = definition("PreToolUse", json!({"type":"command","command":"fixture"}));
    let bytes = serde_json::to_vec_pretty(&settings).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let (source, pin) = load_settings_file(&path, registration(json!({})).origin, &[]).unwrap();
    use sha2::{Digest, Sha256};
    let mut expected = Sha256::new();
    expected.update(path.canonicalize().unwrap().to_string_lossy().as_bytes());
    expected.update([0]);
    expected.update(Sha256::digest(&bytes));
    assert_eq!(source.origin.content_hash, hex::encode(expected.finalize()));
    assert_eq!(source.settings, settings);
    let host = Arc::new(Host::default());
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(
        &runtime,
        Arc::new(PinnedHookHost::new(host.clone(), vec![pin]).unwrap()),
        vec![],
    )
    .await;
    service
        .0
        .replace_scope(
            HookScope::Session {
                session_id: "session".into(),
            },
            vec![source],
        )
        .unwrap();
    service.0.invoke(request("PreToolUse")).await.unwrap();
    assert_eq!(host.calls.load(Ordering::SeqCst), 1);
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn mr49_bound_source_pin_cannot_be_reassigned_to_another_session() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    std::fs::write(
        &path,
        definition("PreToolUse", json!({"type":"command","command":"fixture"})).to_string(),
    )
    .unwrap();
    let mut origin = registration(json!({})).origin;
    origin.session_id = Some("bound".into());
    let (source, pin) = load_settings_file(&path, origin, &[]).unwrap();
    let host = Arc::new(Host::default());
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(
        &runtime,
        Arc::new(PinnedHookHost::new(host.clone(), vec![pin]).unwrap()),
        vec![],
    )
    .await;
    service
        .0
        .replace_scope(
            HookScope::Session {
                session_id: "session".into(),
            },
            vec![source],
        )
        .unwrap();
    let result = service.0.invoke(request("PreToolUse")).await.unwrap();
    assert_eq!(host.calls.load(Ordering::SeqCst), 0);
    assert!(
        result
            .diagnostics
            .iter()
            .any(|message| message.contains("source evidence mismatch"))
    );
    fiber.dispose().await.unwrap();
}
