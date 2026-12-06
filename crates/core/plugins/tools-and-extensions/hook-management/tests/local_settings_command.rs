//! End-to-end simulation: a real Settings file declares a command hook; a real event
//! invocation runs the child process and returns its parsed result to the caller.
#[path = "support/service_snapshot.rs"]
mod service_snapshot;
use codeagent_plugin_configuration_and_feature_flags::{
    SettingsPlugin,
    settings::{SettingsEngine, SettingsPaths},
};
use codeagent_plugin_hook_management::{CodeAgentHooksConfig, CodeAgentHooksPlugin};
use codeagent_plugin_local_subprocess_executor::{
    LocalSubprocessExecutorPlugin, LocalSubprocessHost, LocalSubprocessHostConfig,
};
use configuration_and_feature_flags_contracts::settings::{
    ConfigSource, Document, WorkspaceBinding,
};
use cordis_plugin_sdk::Runtime;
use hook_management_contracts::services::CodeAgentHooksService;
use hook_management_contracts::*;
use serde_json::{Value, json};
use service_snapshot::TestServiceSnapshot;
use std::{collections::BTreeMap, path::Path, sync::Arc, time::Duration};

/// Minimal delegate: supplies the session environment and grants the capabilities the
/// native runner does not own. Command execution is delegated to `NativeHookHost`.
struct Local;
impl HookHost for Local {
    fn workspace_trusted<'a>(&'a self, _: &'a ExecuteCodeAgentHookRequest) -> HookFuture<'a, bool> {
        Box::pin(async { Ok(true) })
    }
    fn environment<'a>(
        &'a self,
        _: &'a HookInvocation,
    ) -> HookFuture<'a, BTreeMap<String, String>> {
        Box::pin(async move {
            let mut env = BTreeMap::new();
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
        Box::pin(async { Ok(true) })
    }
    fn condition<'a>(&'a self, _: &'a str, _: &'a Value) -> HookFuture<'a, bool> {
        Box::pin(async { Ok(true) })
    }
    fn execute<'a>(&'a self, _: &'a HookInvocation) -> HookFuture<'a, HookRawOutput> {
        Box::pin(async { Err(HookError::Unavailable("not a command handler".into())) })
    }
    fn deliver<'a>(
        &'a self,
        _: &'a ExecuteCodeAgentHookRequest,
        _: HookResult,
    ) -> HookFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

fn command(script: String) -> Value {
    #[cfg(windows)]
    {
        let program = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32/WindowsPowerShell/v1.0/powershell.exe");
        json!({"type":"command","command":program,"args":["-NoLogo","-NoProfile","-NonInteractive","-Command",script]})
    }
    #[cfg(unix)]
    {
        json!({"type":"command","command":"/bin/sh","args":["-c",script]})
    }
}

/// Echoes the event payload into a marker file so the test can prove the child was spawned
/// with the expected stdin, then answers with a PreToolUse decision.
#[cfg(windows)]
fn script(marker: &Path) -> String {
    let marker = marker
        .to_string_lossy()
        .replace('\\', "/")
        .replace('\'', "''");
    let mut script = String::from("$i=[Console]::In.ReadToEnd(); [IO.File]::WriteAllText('");
    script.push_str(&marker);
    script.push_str(
        "', $i); '{\"hookSpecificOutput\":{\"hookEventName\":\"PreToolUse\",\"permissionDecision\":\"ask\",\"permissionDecisionReason\":\"local settings hook answered\",\"updatedInput\":{\"command\":\"echo sanitized\"}}}'",
    );
    script
}

#[cfg(unix)]
fn script(marker: &Path) -> String {
    let marker = marker.to_string_lossy().replace('\'', "'\\''");
    let mut script = String::from("cat > '");
    script.push_str(&marker);
    script.push_str(
        "'; printf '%s' '{\"hookSpecificOutput\":{\"hookEventName\":\"PreToolUse\",\"permissionDecision\":\"ask\",\"permissionDecisionReason\":\"local settings hook answered\",\"updatedInput\":{\"command\":\"echo sanitized\"}}}'",
    );
    script
}

fn request(cwd: &Path, session: &str) -> ExecuteCodeAgentHookRequest {
    ExecuteCodeAgentHookRequest {
        invocation_id: None,
        recheck: None,
        hook_name: "PreToolUse".into(),
        cwd: cwd.to_path_buf(),
        session_id: session.into(),
        input: json!({"tool_name":"Bash","tool_input":{"command":"rm -rf build/"}}),
        managed: false,
        decision_only: false,
        budget: Duration::from_secs(15),
        non_interactive: true,
    }
}

#[tokio::test]
async fn command_hook_from_settings_file_runs_and_returns_its_result() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    let user = temp.path().join("user");
    let additional = temp.path().join("additional");
    std::fs::create_dir_all(root.join(".cac")).unwrap();
    std::fs::create_dir_all(&user).unwrap();
    std::fs::create_dir_all(&additional).unwrap();

    // The only hook declaration is a real command in a real project Settings file.
    let marker = temp.path().join("hook-stdin.json");
    std::fs::write(
        root.join(".cac/settings.json"),
        json!({"hooks":{"PreToolUse":[{"hooks":[command(script(&marker))]}]}}).to_string(),
    )
    .unwrap();

    let engine = Arc::new(SettingsEngine::new(SettingsPaths {
        home_dir: temp.path().into(),
        user_dir: user.clone(),
        additional_dir: Some(additional),
    }));
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let settings = runtime
        .context()
        .plugin(SettingsPlugin, engine.clone())
        .await
        .unwrap();
    // Command handlers borrow the provider-owned executor; the host owns its resource pool.
    let executor_host = LocalSubprocessHost::new(LocalSubprocessHostConfig {
        capacity: std::num::NonZeroUsize::new(4).unwrap(),
        retirement_observation_timeout: Duration::from_secs(5),
        post_kill_confirmation_timeout: Duration::from_secs(5),
    })
    .unwrap();
    runtime
        .context()
        .plugin(LocalSubprocessExecutorPlugin, executor_host.executor())
        .await
        .unwrap();
    let hooks = runtime
        .context()
        .plugin(
            CodeAgentHooksPlugin,
            CodeAgentHooksConfig::native(Arc::new(Local), vec![]),
        )
        .await
        .unwrap();
    let service = runtime
        .context()
        .service_snapshot::<CodeAgentHooksService>()
        .unwrap();

    service
        .0
        .initialize_workspace_session(
            "local".into(),
            WorkspaceBinding {
                root: root.clone(),
                directory: root.clone(),
                enabled_sources: Some(vec![
                    ConfigSource::User,
                    ConfigSource::Additional,
                    ConfigSource::Project,
                    ConfigSource::Local,
                ]),
                flag_document: Some(serde_json::from_value::<Document>(json!({})).unwrap()),
            },
        )
        .await
        .unwrap();
    assert_eq!(service.0.list(&root, "local").unwrap().len(), 1);

    let result = service.0.execute(request(&root, "local")).await.unwrap();

    // The child really ran, and it received the event payload on stdin.
    let stdin: Value =
        serde_json::from_str(&std::fs::read_to_string(&marker).expect("hook command did not run"))
            .unwrap();
    assert_eq!(stdin["hook_event_name"], "PreToolUse");
    assert_eq!(stdin["tool_input"]["command"], "rm -rf build/");

    // Its stdout was decoded into the caller-visible batch.
    assert_eq!(result.outcome, HookOutcome::Success, "{result:?}");
    assert_eq!(result.decision, Some(HookDecision::Ask));
    assert_eq!(
        result.updated_input,
        Some(json!({"command": "echo sanitized"}))
    );
    assert_eq!(result.results.len(), 1);
    assert!(result.results[0].succeeded, "{result:?}");
    assert_eq!(
        result.results[0].reason.as_deref(),
        Some("local settings hook answered")
    );
    assert_eq!(
        result.results[0]
            .provenance
            .as_ref()
            .map(|origin| origin.kind),
        Some(HookSourceKind::Settings)
    );
    assert_eq!(
        result.results[0]
            .provenance
            .as_ref()
            .unwrap()
            .content_hash
            .len(),
        64,
        "settings source digest"
    );

    hooks.dispose().await.unwrap();
    settings.dispose().await.unwrap();
}
