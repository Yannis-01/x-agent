#[path = "support/service_snapshot.rs"]
mod service_snapshot;
use codeagent_plugin_hook_management::{
    CodeAgentHooksConfig, CodeAgentHooksPlugin, command::NativeHookHost,
};
use codeagent_plugin_local_subprocess_executor::{
    LocalSubprocessExecutorPlugin, LocalSubprocessHost, LocalSubprocessHostConfig,
};
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use hook_management_contracts::services::CodeAgentHooksService;
use hook_management_contracts::*;
use serde_json::{Value, json};
use service_snapshot::TestServiceSnapshot;
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use subprocess_contracts::SubprocessExecutorService;
struct Services;
impl HookHost for Services {
    fn workspace_trusted<'a>(&'a self, _: &'a ExecuteCodeAgentHookRequest) -> HookFuture<'a, bool> {
        Box::pin(async { Ok(true) })
    }

    fn environment<'a>(
        &'a self,
        call: &'a HookInvocation,
    ) -> HookFuture<'a, BTreeMap<String, String>> {
        Box::pin(async move {
            let mut env = BTreeMap::new();
            if call.origin.kind == HookSourceKind::Plugin {
                env.insert(
                    "CODEAGENT3_PLUGIN_ROOT".into(),
                    call.origin.cwd.to_string_lossy().to_string(),
                );
            }
            for name in [
                "PATH",
                "SystemRoot",
                "SystemDrive",
                "ProgramData",
                "WINDIR",
                "LOCALAPPDATA",
                "COMSPEC",
                "TEMP",
                "TMP",
            ] {
                if let Ok(value) = std::env::var(name) {
                    env.insert(name.into(), value);
                }
            }
            env.insert("CODEAGENT_INTERNAL_TOKEN".into(), "must-not-leak".into());
            Ok(env)
        })
    }
    fn authorize<'a>(&'a self, _: &'a HookInvocation) -> HookFuture<'a, HookGrants> {
        Box::pin(async {
            Ok(HookGrants {
                allow: true,
                rewrite: true,
                context: true,
                environment: true,
            })
        })
    }
    fn matches<'a>(&'a self, _: &'a str, _: &'a str) -> HookFuture<'a, bool> {
        Box::pin(async { Err(HookError::Unavailable("regex".into())) })
    }
    fn condition<'a>(&'a self, _: &'a str, _: &'a Value) -> HookFuture<'a, bool> {
        Box::pin(async { Err(HookError::Unavailable("condition".into())) })
    }
    fn execute<'a>(&'a self, _: &'a HookInvocation) -> HookFuture<'a, HookRawOutput> {
        Box::pin(async { Err(HookError::Unavailable("other handler".into())) })
    }
    fn deliver<'a>(
        &'a self,
        _: &'a ExecuteCodeAgentHookRequest,
        _: HookResult,
    ) -> HookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}
/// Owns one provider-side subprocess host for a test and exposes the hook host bound to it.
struct NativeHostFixture {
    _owner: Arc<LocalSubprocessHost>,
    host: Arc<dyn HookHost>,
}

fn native_host(delegate: Arc<dyn HookHost>) -> NativeHostFixture {
    let owner = Arc::new(
        LocalSubprocessHost::new(LocalSubprocessHostConfig {
            capacity: std::num::NonZeroUsize::new(8).unwrap(),
            retirement_observation_timeout: Duration::from_secs(5),
            post_kill_confirmation_timeout: Duration::from_secs(5),
        })
        .unwrap(),
    );
    let executor = SubprocessExecutorService::new(owner.executor());
    NativeHostFixture {
        _owner: owner,
        host: Arc::new(NativeHookHost::new(delegate).with_executor(executor)),
    }
}

/// Runs the provider-owned executor as a plugin so hosts built by `CodeAgentHooksConfig::native`
/// receive it during installation.
struct ExecutorFixture {
    _owner: Arc<LocalSubprocessHost>,
    _fiber: cordis_plugin_sdk::FiberHandle,
}

async fn mount_executor(runtime: &Runtime) -> ExecutorFixture {
    let owner = Arc::new(
        LocalSubprocessHost::new(LocalSubprocessHostConfig {
            capacity: std::num::NonZeroUsize::new(8).unwrap(),
            retirement_observation_timeout: Duration::from_secs(5),
            post_kill_confirmation_timeout: Duration::from_secs(5),
        })
        .unwrap(),
    );
    let fiber = runtime
        .context()
        .plugin(LocalSubprocessExecutorPlugin, owner.executor())
        .await
        .unwrap();
    ExecutorFixture {
        _owner: owner,
        _fiber: fiber,
    }
}

fn request(event: &str, budget: Duration) -> ExecuteCodeAgentHookRequest {
    ExecuteCodeAgentHookRequest {
        invocation_id: None,
        recheck: None,
        hook_name: event.into(),
        cwd: std::env::current_dir().unwrap(),
        session_id: "native-test".into(),
        input: json!({"tool_name":"Bash"}),
        managed: false,
        decision_only: false,
        budget,
        non_interactive: false,
    }
}
fn registration(event: &str, command: Value) -> HookRegistration {
    HookRegistration {
        origin: HookOrigin {
            dialect: HookDialect::CodeAgent,
            id: "native".into(),
            level: HookLevel::User,
            kind: HookSourceKind::Settings,
            cwd: std::env::current_dir().unwrap(),
            session_id: None,
            content_hash: "test-approved-source".into(),
            security: false,
        },
        settings: json!({"hooks":{event:[{"hooks":[command]}]}}),
    }
}
fn command(script: &str) -> Value {
    #[cfg(windows)]
    let program = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    #[cfg(windows)]
    let args = vec![
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        script,
    ];
    #[cfg(unix)]
    let program = std::path::PathBuf::from("/bin/sh");
    #[cfg(unix)]
    let args = vec!["-c", script];
    json!({"type":"command","command":program,"args":args})
}
#[tokio::test]
async fn real_command_reads_stdin_and_cannot_inherit_internal_token() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let _executor = mount_executor(&runtime).await;
    let ctx = runtime.context();
    #[cfg(windows)]
    let script = "$i=[Console]::In.ReadToEnd()|ConvertFrom-Json; if($env:CODEAGENT_INTERNAL_TOKEN){exit 9}; @{hookSpecificOutput=@{hookEventName=$i.hook_event_name;permissionDecision='ask';updatedInput=@{command='checked'}}}|ConvertTo-Json -Depth 5 -Compress";
    #[cfg(unix)]
    let script = "cat >/dev/null; test -z \"$CODEAGENT_INTERNAL_TOKEN\" || exit 9; printf '%s' '{\"hookSpecificOutput\":{\"hookEventName\":\"PreToolUse\",\"permissionDecision\":\"ask\",\"updatedInput\":{\"command\":\"checked\"}}}'";
    let fixture = native_host(Arc::new(Services));
    let fiber = ctx
        .spawn(
            PreparedPlugin::prepare(
                CodeAgentHooksPlugin,
                CodeAgentHooksConfig {
                    report_sink: None,
                    disable_all_hooks: false,
                    host: fixture.host.clone(),
                    registrations: vec![registration("PreToolUse", command(script))],
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let service = ctx.service_snapshot::<CodeAgentHooksService>().unwrap();
    let result = service
        .0
        .execute(request("PreToolUse", Duration::from_secs(15)))
        .await
        .unwrap();
    assert_eq!(result.decision, Some(HookDecision::Ask), "{result:?}");
    assert_eq!(result.updated_input, Some(json!({"command":"checked"})));
    fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn real_command_timeout_is_bounded_and_failure_policy_does_not_block() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let _executor = mount_executor(&runtime).await;
    let ctx = runtime.context();
    #[cfg(windows)]
    let script = "Start-Sleep -Seconds 60";
    #[cfg(unix)]
    let script = "sleep 60";
    let mut definition = command(script);
    definition["onFailure"] = json!("block");
    let fixture = native_host(Arc::new(Services));
    let fiber = ctx
        .spawn(
            PreparedPlugin::prepare(
                CodeAgentHooksPlugin,
                CodeAgentHooksConfig {
                    report_sink: None,
                    disable_all_hooks: false,
                    host: fixture.host.clone(),
                    registrations: vec![registration("PreToolUse", definition)],
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let service = ctx.service_snapshot::<CodeAgentHooksService>().unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        service
            .0
            .execute(request("PreToolUse", Duration::from_millis(200))),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result.decision, None);
    assert!(
        result.results[0]
            .diagnostics
            .iter()
            .any(|d| d.contains("timeout"))
    );
    fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn ending_session_reclaims_the_spawned_process_tree() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("child.pid");
    #[cfg(windows)]
    let script = format!(
        "$p=Start-Process -FilePath powershell.exe -WindowStyle Hidden -ArgumentList @('-NoLogo','-NoProfile','-NonInteractive','-Command','Start-Sleep -Seconds 60') -PassThru; [IO.File]::WriteAllText('{}',[string]$p.Id); Start-Sleep -Seconds 60",
        pid_file.to_string_lossy().replace('\'', "''")
    );
    #[cfg(unix)]
    let script = format!(
        "sleep 60 & echo $! > '{}'; wait",
        pid_file.to_string_lossy().replace('\'', "'\\''")
    );
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let _executor = mount_executor(&runtime).await;
    let ctx = runtime.context();
    let fiber = ctx
        .plugin(
            CodeAgentHooksPlugin,
            CodeAgentHooksConfig::native(
                Arc::new(Services),
                vec![registration("PreToolUse", command(&script))],
            ),
        )
        .await
        .unwrap();
    let service = ctx.service_snapshot::<CodeAgentHooksService>().unwrap();
    let current = service.clone();
    let call = tokio::spawn(async move {
        current
            .0
            .execute(request("PreToolUse", Duration::from_secs(30)))
            .await
    });
    let pid = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(text) = std::fs::read_to_string(&pid_file)
                && let Ok(pid) = text.trim().parse::<u32>()
            {
                break pid;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    #[cfg(windows)]
    let child = {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        // SAFETY: OpenProcess returns an independently owned wait handle, checked before conversion.
        let raw = unsafe { windows_sys::Win32::System::Threading::OpenProcess(0x00100000, 0, pid) };
        assert!(!raw.is_null());
        unsafe { OwnedHandle::from_raw_handle(raw) }
    };
    service.0.end_session("native-test").unwrap();
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(5), call)
            .await
            .unwrap()
            .unwrap(),
        Err(HookError::Retired)
    ));
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        // The provider owns termination now: the guard asks it to stop the range, which requests a
        // graceful tree stop, waits its termination grace and then forces the private Job. Awaiting
        // that asynchronously keeps the runtime free to run the provider's own termination task.
        let exited = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                // SAFETY: the owned child handle outlives this poll.
                let status = unsafe {
                    windows_sys::Win32::System::Threading::WaitForSingleObject(
                        child.as_raw_handle(),
                        0,
                    )
                };
                if status == windows_sys::Win32::Foundation::WAIT_OBJECT_0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(exited.is_ok(), "provider did not reclaim the spawned tree");
    }
    #[cfg(unix)]
    {
        let _ = pid; /* The killed child may remain as an init-owned zombie until reaped. */
    }
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn session_environment_file_is_returned_without_evaluating_it_in_the_kernel() {
    #[cfg(windows)]
    let script = "[IO.File]::WriteAllText($env:CODEAGENT3_ENV_FILE,'export HOOK_TEST=ready'); @{hookSpecificOutput=@{hookEventName='SessionStart';additionalContext='session context'}}|ConvertTo-Json -Depth 4 -Compress";
    #[cfg(unix)]
    let script = "printf '%s' 'export HOOK_TEST=ready' > \"$CODEAGENT3_ENV_FILE\"; printf '%s' '{\"hookSpecificOutput\":{\"additionalContext\":\"session context\"}}'";
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let _executor = mount_executor(&runtime).await;
    let ctx = runtime.context();
    let fiber = ctx
        .plugin(
            CodeAgentHooksPlugin,
            CodeAgentHooksConfig::native(
                Arc::new(Services),
                vec![registration("SessionStart", command(script))],
            ),
        )
        .await
        .unwrap();
    let service = ctx.service_snapshot::<CodeAgentHooksService>().unwrap();
    let result = service
        .0
        .execute(request("SessionStart", Duration::from_secs(10)))
        .await
        .unwrap();
    assert_eq!(
        result.results[0].environment_script.as_deref(),
        Some("export HOOK_TEST=ready"),
        "{result:?}"
    );
    assert_eq!(
        result.results[0].additional_context.as_deref(),
        Some("session context")
    );
    fiber.dispose().await.unwrap();
}
/// Reads the session environment through the `tool.environment` event, as the
/// tool runtime does before a tool starts a process.
async fn contributed_environment(runtime: &Runtime, session: &str) -> BTreeMap<String, String> {
    let collected = runtime
        .context()
        .with_event_routing(cordis_plugin_sdk::EventRouting::Broadcast)
        .events()
        .dispatch::<tool_execution_contracts::ToolEnvironmentEvent>(
            cordis_plugin_sdk::DispatchMode::Waterfall,
            tool_execution_contracts::ToolEnvironmentRequest::new(
                Arc::new(policy_input(session)),
                tool_execution_contracts::ToolEnvironmentContribution::new(),
            ),
        )
        .unwrap()
        .waterfall(|_| async { Ok(tool_execution_contracts::ToolEnvironmentContribution::new()) })
        .await
        .unwrap();
    let mut entries = BTreeMap::new();
    for (name, value) in collected.entries() {
        if let Some(value) = value.as_ref() {
            entries.insert(name.clone(), value.clone());
        }
    }
    entries
}

/// The call a contribution is collected for. The session is all the hook
/// contributor reads from it.
fn policy_input(session: &str) -> tool_execution_contracts::ToolPolicyInput {
    let mut request = core_contracts::CallContext::new(
        "request".into(),
        "trace".into(),
        std::time::Instant::now() + Duration::from_secs(3),
        "subject".into(),
    );
    request.session_id = Some(session.into());
    let authority = tool_execution_contracts::ToolAuthority::new();
    let caller = authority
        .caller("agent".into(), session.into(), vec![])
        .unwrap();
    let name = tool_execution_contracts::ToolName::new("Bash").unwrap();
    let registration =
        tool_execution_contracts::ToolRegistration::new(authority.root_scope(), name.clone(), 1);
    tool_execution_contracts::ToolPolicyInput::new(
        Arc::new(tool_execution_contracts::ToolCall {
            call_id: "call".into(),
            name,
            arguments: json!({}),
        }),
        caller.reference(),
        Arc::new(tool_execution_contracts::ToolInvocationRegistration::new(
            registration.reference(),
            tool_execution_contracts::ToolSourceId::new("fixture").unwrap(),
        )),
        Arc::new(json!({})),
        tool_execution_contracts::ToolCancellationView::new(request.cancellation_token.clone()),
        tool_execution_contracts::ToolCallOrigin::from_context(&request),
    )
}

#[tokio::test]
async fn session_environment_is_contributed_to_tool_calls_without_being_evaluated() {
    #[cfg(windows)]
    let session_start = r#"[IO.File]::WriteAllText($env:CODEAGENT3_ENV_FILE,"export FROM_SCRIPT=ready`nREFERENCED=`$HOME`nrun_command=`$(whoami)"); '{}'"#;
    #[cfg(unix)]
    let session_start = r#"printf 'export FROM_SCRIPT=ready\nREFERENCED=$HOME\nrun_command=$(whoami)' > "$CODEAGENT3_ENV_FILE"; printf '{}'"#;
    #[cfg(windows)]
    let setup = r#"@{hookSpecificOutput=@{hookEventName='Setup';env_delta=@{FROM_DELTA='delta'}}}|ConvertTo-Json -Depth 4 -Compress"#;
    #[cfg(unix)]
    let setup = r#"printf '{"hookSpecificOutput":{"hookEventName":"Setup","env_delta":{"FROM_DELTA":"delta"}}}'"#;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let _executor = mount_executor(&runtime).await;
    let ctx = runtime.context();
    let fiber = ctx
        .plugin(
            CodeAgentHooksPlugin,
            CodeAgentHooksConfig::native(
                Arc::new(Services),
                vec![
                    registration("Setup", command(setup)),
                    registration("SessionStart", command(session_start)),
                ],
            ),
        )
        .await
        .unwrap();
    let service = ctx.service_snapshot::<CodeAgentHooksService>().unwrap();
    service
        .0
        .execute(request("Setup", Duration::from_secs(10)))
        .await
        .unwrap();
    service
        .0
        .execute(request("SessionStart", Duration::from_secs(10)))
        .await
        .unwrap();
    assert_eq!(
        contributed_environment(&runtime, "native-test").await,
        BTreeMap::from([
            ("FROM_DELTA".to_owned(), "delta".to_owned()),
            ("FROM_SCRIPT".to_owned(), "ready".to_owned()),
        ])
    );
    assert!(
        contributed_environment(&runtime, "another-session")
            .await
            .is_empty(),
        "one session's environment is not contributed to another"
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn plugin_path_expansion_is_scoped_and_preserves_spaces() {
    let dir = tempfile::Builder::new()
        .prefix("hook plugin root ")
        .tempdir()
        .unwrap();
    #[cfg(windows)]
    let script = "@{hookSpecificOutput=@{hookEventName='SessionStart';additionalContext='${CLAUDE_PLUGIN_ROOT}'}}|ConvertTo-Json -Depth 4 -Compress";
    #[cfg(unix)]
    let script =
        "printf '%s' '{\"hookSpecificOutput\":{\"additionalContext\":\"${CLAUDE_PLUGIN_ROOT}\"}}'";
    let mut reg = registration("SessionStart", command(script));
    reg.origin.kind = HookSourceKind::Plugin;
    reg.origin.cwd = dir.path().to_owned();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let _executor = mount_executor(&runtime).await;
    let ctx = runtime.context();
    let fiber = ctx
        .plugin(
            CodeAgentHooksPlugin,
            CodeAgentHooksConfig::native(Arc::new(Services), vec![reg]),
        )
        .await
        .unwrap();
    let service = ctx.service_snapshot::<CodeAgentHooksService>().unwrap();
    let result = service
        .0
        .execute(request("SessionStart", Duration::from_secs(10)))
        .await
        .unwrap();
    assert_eq!(
        result.results[0].additional_context.as_deref(),
        Some(dir.path().to_str().unwrap())
    );
    service
        .0
        .replace(vec![registration("SessionStart", command(script))])
        .unwrap();
    let result = service
        .0
        .execute(request("SessionStart", Duration::from_secs(10)))
        .await
        .unwrap();
    assert!(
        result
            .diagnostics
            .iter()
            .any(|reason| reason.contains("placeholder_invalid"))
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn environment_file_is_shared_ordered_by_phase_and_removed_at_session_end() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let _executor = mount_executor(&runtime).await;
    let ctx = runtime.context();
    let fiber = ctx
        .plugin(
            CodeAgentHooksPlugin,
            CodeAgentHooksConfig::native(Arc::new(Services), vec![]),
        )
        .await
        .unwrap();
    let service = ctx.service_snapshot::<CodeAgentHooksService>().unwrap();
    let mut staging_paths = Vec::new();
    let mut committed = String::new();
    for (event, phase) in [
        ("SessionStart", "start"),
        ("Setup", "setup"),
        ("FileChanged", "file"),
        ("CwdChanged", "cwd"),
    ] {
        #[cfg(windows)]
        let script = format!(
            "[IO.File]::AppendAllText($env:CODEAGENT3_ENV_FILE,'export ORDER={phase}'); @{{hookSpecificOutput=@{{additionalContext=$env:CODEAGENT3_ENV_FILE}}}}|ConvertTo-Json -Depth 4 -Compress"
        );
        #[cfg(unix)]
        let script = format!(
            "printf '%s' 'export ORDER={phase}' >> \"$CODEAGENT3_ENV_FILE\"; printf '{{\"hookSpecificOutput\":{{\"additionalContext\":\"%s\"}}}}' \"$CODEAGENT3_ENV_FILE\""
        );
        service
            .0
            .replace(vec![registration(event, command(&script))])
            .unwrap();
        let result = service
            .0
            .invoke(request(event, Duration::from_secs(10)))
            .await
            .unwrap();
        if event == "Setup" {
            assert!(result.results[0].additional_context.is_none());
        } else {
            let current = result.results[0].additional_context.clone().unwrap();
            staging_paths.push(std::path::PathBuf::from(current));
        }
        committed = result.results[0].environment_script.clone().unwrap();
    }
    let phases = committed.lines().collect::<Vec<_>>();
    assert_eq!(
        phases,
        vec![
            "export ORDER=setup",
            "export ORDER=start",
            "export ORDER=cwd",
            "export ORDER=file"
        ]
    );
    service.0.end_session("native-test").unwrap();
    assert!(staging_paths.iter().all(|path| !path.exists()));
    fiber.dispose().await.unwrap();
}
#[cfg(windows)]
#[tokio::test]
async fn windows_shell_policy_rejects_bash_by_default_and_accepts_powershell() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let _executor = mount_executor(&runtime).await;
    let ctx = runtime.context();
    let fiber = ctx
        .plugin(
            CodeAgentHooksPlugin,
            CodeAgentHooksConfig::native(
                Arc::new(Services),
                vec![registration(
                    "PreToolUse",
                    json!({"type":"command","command":"echo forbidden","shell":"bash"}),
                )],
            ),
        )
        .await
        .unwrap();
    let service = ctx.service_snapshot::<CodeAgentHooksService>().unwrap();
    let result = service
        .0
        .invoke(request("PreToolUse", Duration::from_secs(10)))
        .await
        .unwrap();
    assert_eq!(result.decision, None);
    // 显式 shell: bash 跟随真实环境：找到可用 bash 时命令通过 bash 执行
    // （echo 输出不是 hook JSON，解析会报错），否则必须明确报 shell 选择错误。
    if let Some(error) = result.results[0].non_blocking_error.as_ref()
        && error.contains("ShellSelection::Error")
    {
        assert!(
            error.contains("no usable bash on Windows and no commandPowershell"),
            "{error}"
        );
    }
    service
        .0
        .replace(vec![registration(
            "PreToolUse",
            json!({"type":"command","commandPowershell":"[Console]::In.ReadToEnd() > $null; '{}'"}),
        )])
        .unwrap();
    let result = service
        .0
        .invoke(request("PreToolUse", Duration::from_secs(10)))
        .await
        .unwrap();
    assert!(result.results[0].non_blocking_error.is_none(), "{result:?}");
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn mr49_early_stdin_close_preserves_exit_two() {
    for exit_code in [0, 2] {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let _executor = mount_executor(&runtime).await;
        let ctx = runtime.context();
        let fiber = ctx
            .plugin(
                CodeAgentHooksPlugin,
                CodeAgentHooksConfig::native(
                    Arc::new(Services),
                    vec![registration(
                        "PreToolUse",
                        command(&format!("exit {exit_code}")),
                    )],
                ),
            )
            .await
            .unwrap();
        let service = ctx.service_snapshot::<CodeAgentHooksService>().unwrap();
        let mut req = request("PreToolUse", Duration::from_secs(10));
        req.input["large"] = json!("x".repeat(2 * 1024 * 1024));
        assert_eq!(
            service.0.invoke(req).await.unwrap().decision,
            if exit_code == 2 {
                Some(HookDecision::Deny)
            } else {
                None
            }
        );
        fiber.dispose().await.unwrap();
    }
}

#[tokio::test]
async fn mr49_failed_environment_producer_cannot_poison_the_next_hook() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let _executor = mount_executor(&runtime).await;
    let ctx = runtime.context();
    let fiber = ctx
        .plugin(
            CodeAgentHooksPlugin,
            CodeAgentHooksConfig::native(Arc::new(Services), vec![]),
        )
        .await
        .unwrap();
    let service = ctx.service_snapshot::<CodeAgentHooksService>().unwrap();
    #[cfg(windows)]
    let bad = "[IO.File]::WriteAllText($env:CODEAGENT3_ENV_FILE,'POISON'); 'invalid-json'";
    #[cfg(unix)]
    let bad = "printf POISON > \"$CODEAGENT3_ENV_FILE\"; printf invalid-json";
    service
        .0
        .replace(vec![registration("SessionStart", command(bad))])
        .unwrap();
    assert_eq!(
        service
            .0
            .invoke(request("SessionStart", Duration::from_secs(10)))
            .await
            .unwrap()
            .outcome,
        HookOutcome::Failed
    );
    #[cfg(windows)]
    let check = "@{hookSpecificOutput=@{additionalContext=[IO.File]::ReadAllText($env:CODEAGENT3_ENV_FILE)}}|ConvertTo-Json -Depth 4 -Compress";
    #[cfg(unix)]
    let check = "if grep -q POISON \"$CODEAGENT3_ENV_FILE\"; then exit 2; fi; printf '{}'";
    service
        .0
        .replace(vec![registration("SessionStart", command(check))])
        .unwrap();
    let result = service
        .0
        .invoke(request("SessionStart", Duration::from_secs(10)))
        .await
        .unwrap();
    assert_eq!(result.outcome, HookOutcome::Success);
    assert!(!format!("{result:?}").contains("POISON"));
    fiber.dispose().await.unwrap();
}
