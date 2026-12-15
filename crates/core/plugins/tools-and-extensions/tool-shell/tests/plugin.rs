//! ShellExecutorPlugin publishes the Shell service over the Subprocess port.

#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/shell_environment.rs"]
mod shell_environment;

use codeagent_plugin_local_subprocess_executor::{
    LocalSubprocessExecutorPlugin, LocalSubprocessHost, LocalSubprocessHostConfig,
};
use codeagent_plugin_tool_runtime::{ToolRuntimeHost, ToolRuntimeProviderPlugin};
use codeagent_plugin_tool_shell::*;
use cordis_plugin_sdk::Service;
use cordis_plugin_sdk::*;
use shell_contracts::*;
use std::{num::NonZeroUsize, sync::Arc, time::Duration};
use tool_execution_contracts::*;

use fixture::*;
use shell_environment::programs;

#[tokio::test]
async fn shell_executor_plugin_publishes_service_and_rejects_calls_after_retire() {
    let f = Fixture::new().await;
    let service = f
        .context
        .get::<ShellExecutorService>()
        .expect("shell service must be published");
    assert_eq!(ShellExecutorService::NAME, "codeagent.shell.executor");
    let _ = service;
    assert!(
        f.shell_owner
            .dispose()
            .await
            .unwrap()
            .cleanup_failures
            .is_empty()
    );
    let invocation = invoke(
        &f,
        call("Bash", serde_json::json!({"command": "printf leaked"})),
    )
    .await;
    assert!(invocation.outcome().is_err());
    let _ = f.tool_owner.dispose().await;
    let _ = f.subprocess_owner.dispose().await;
    let _ = f.runtime_owner.dispose().await;
}

#[tokio::test]
async fn shell_suite_registers_each_selected_shell_and_withdraws_them_together() {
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
    let context = runtime.context();
    let _runtime_owner = context
        .spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host).unwrap())
        .await
        .unwrap();
    let service = lookup::<ToolRuntimeService>(&context).unwrap();
    let native = LocalSubprocessHost::new(LocalSubprocessHostConfig {
        capacity: NonZeroUsize::new(8).unwrap(),
        retirement_observation_timeout: Duration::from_secs(5),
        post_kill_confirmation_timeout: Duration::from_secs(3),
    })
    .unwrap();
    let _subprocess_owner = context
        .plugin(LocalSubprocessExecutorPlugin, native.executor())
        .await
        .unwrap();
    let selected = programs();
    let bash = selected
        .iter()
        .find(|(kind, _)| *kind == ShellKind::Bash)
        .map(|(_, program)| program.clone());
    let powershell = selected
        .iter()
        .find(|(kind, _)| *kind == ShellKind::PowerShell)
        .map(|(_, program)| program.clone());
    let shell_config = ShellExecutorPluginConfig {
        shell: ShellExecutorConfig {
            bash: bash.clone(),
            powershell: powershell.clone(),
            termination_grace: Duration::from_secs(5),
        },
        max_in_flight: NonZeroUsize::new(8).unwrap(),
        retirement_observation_timeout: Duration::from_secs(5),
    };
    let _shell_owner = context
        .plugin(ShellExecutorPlugin, shell_config)
        .await
        .unwrap();
    let mut shells = Vec::new();
    for (kind, _) in &selected {
        shells.push(ShellToolConfig {
            kind: *kind,
            registration: registration(),
            required_capabilities: Vec::new(),
            options: ShellForegroundOptions {
                cwd: std::env::current_dir().unwrap(),
                env: Default::default(),
                output_limit_bytes: NonZeroUsize::new(65536).unwrap(),
                powershell_edition: PowerShellEdition::Unknown,
                powershell_available: false,
                entrypoint: None,
                embedded_search_tools: None,
            },
            jobs: None,
            required_before: Vec::new(),
        });
    }
    let owner = context
        .plugin(
            ToolShellPlugin,
            ToolShellConfig {
                scope: authority.root_scope(),
                shells,
            },
        )
        .await
        .unwrap();
    let access = ToolAccessPolicy::new(
        authority
            .caller("caller".into(), "session".into(), vec![])
            .unwrap(),
        authority.root_scope(),
        None,
        Default::default(),
    )
    .unwrap();
    for name in [BASH_TOOL_NAME, POWERSHELL_TOOL_NAME] {
        let found = service
            .lookup(&ToolName::new(name).unwrap(), &access)
            .unwrap_or_else(|error| panic!("lookup {name}: {error}"));
        assert!(found.is_some(), "{name} was not registered");
    }

    let report = owner.dispose().await.unwrap();
    assert!(report.cleanup_failures.is_empty());
    for name in [BASH_TOOL_NAME, POWERSHELL_TOOL_NAME] {
        let found = service
            .lookup(&ToolName::new(name).unwrap(), &access)
            .unwrap_or_else(|error| panic!("lookup {name}: {error}"));
        assert!(found.is_none(), "{name} outlived its suite");
    }
}
