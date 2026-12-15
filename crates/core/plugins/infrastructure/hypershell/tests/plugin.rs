//! 执行插件的生命周期：配置校验，以及在没有沙箱程序时照常完成初始化。
//!
//! 本机没有 `hypershell.exe` 和 `wrsb.exe` 时，插件把沙箱报告为不可用，
//! 但挂载成功，宿主可以正常启动。

use codeagent_plugin_hypershell::{SandboxRuntimeConfig, SandboxRuntimePlugin};
use cordis_plugin_sdk::*;
use sandbox_execution_contracts::{SandboxRunRequest, SandboxRuntime, SandboxRuntimeService, SandboxUnavailable};
use std::{num::NonZeroUsize, path::PathBuf, sync::Arc, time::Duration};

fn config() -> SandboxRuntimeConfig {
    SandboxRuntimeConfig {
        programs_directory: Some(std::env::temp_dir().join("codeagent-sandbox-missing").join("sandbox")),
        state_directory: Some(std::env::temp_dir().join("codeagent-sandbox-test")),
        poll_timeout_ms: 200,
        max_in_flight: NonZeroUsize::new(8).expect("nonzero"),
        shutdown_grace: Duration::from_secs(5),
    }
}

fn request() -> SandboxRunRequest {
    SandboxRunRequest {
        argv: vec![PathBuf::from(std::env::current_dir().unwrap()).join("shell").into_os_string()],
        tool: sandbox_execution_contracts::CommandTool::PowerShell,
        cwd: std::env::current_dir().unwrap(),
        env: Default::default(),
        stdin: None,
        timeout: None,
        max_output_bytes: 1,
        restrictions: Default::default(),
        cancellation: core_contracts::CancellationToken::new(),
        audit_log_directory: None,
    background: false,
    }
}

#[test]
fn prepare_rejects_an_invalid_configuration() {
    let plugin = SandboxRuntimePlugin;
    let mut invalid = config();
    invalid.poll_timeout_ms = 1001;
    assert!(Plugin::prepare(&plugin, invalid).is_err());
    let mut zero_grace = config();
    zero_grace.shutdown_grace = Duration::ZERO;
    assert!(Plugin::prepare(&plugin, zero_grace).is_err());
}

#[tokio::test]
async fn without_sandbox_programs_the_plugin_still_mounts_and_reports_them() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let owner = context
        .plugin(SandboxRuntimePlugin, config())
        .await
        .expect("the plugin mounts without any sandbox program");
    let service = context
        .get::<SandboxRuntimeService>()
        .expect("the runtime service is published");
    let service = Arc::clone(service.trace(context.clone()).original());
    assert_eq!(<SandboxRuntimeService as Service>::NAME, "codeagent.sandbox.runtime");
    assert_eq!(
        service.assess(Arc::new(request())).await,
        Err(SandboxUnavailable::NotInstalled)
    );
    owner.dispose().await.unwrap();
}
