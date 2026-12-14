//! 配置使能后的端到端路由证明：Bash 工具调用进入 hypershell 沙箱执行。
//!
//! 证明方法：工具在沙箱内执行 `readlink /proc/self/ns/mnt`，其挂载命名空间
//! inode 必然不同于宿主进程——只有真的经过了 hypershell provider 才会出现。
//! 装配方式与生产 bootstrap 同型（tool-shell tests/support/fixture.rs 裁剪，
//! 唯一差异是 SubprocessExecutor 换成 hypershell provider）。
//!
//! 前置条件（#[ignore] 的原因）：HYPERSHELL_BIN 指向已构建的 hypershell
//! 二进制。运行方式：
//!   HYPERSHELL_BIN=/path/to/hypershell \
//!     cargo test -p codeagent-plugin-hypershell --test e2e_routing -- --ignored

use codeagent_plugin_hypershell::{HypershellConfig, HypershellPlugin};
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_tool_runtime::{
    ToolBeforePolicyConfig, ToolBeforePolicyPlugin, ToolInputRewriterConfig,
    ToolInputRewriterPlugin, ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderError,
    ToolRuntimeProviderPlugin,
};
use codeagent_plugin_tool_shell::{
    BASH_TOOL_NAME, ShellExecutorConfig, ShellExecutorPlugin, ShellExecutorPluginConfig,
    ShellForegroundConfig, ShellForegroundOptions, ShellForegroundPlugin, bash_rewriter,
};
use cordis_plugin_sdk::*;
use core_contracts::{CallContext, CancellationToken};
use shell_contracts::ShellKind;
use std::{
    ffi::OsString,
    num::NonZeroUsize,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tool_execution_contracts::*;

const SANDBOX_MARKER: &str = "hypershell-routing-proof";

#[test]
#[ignore = "requires HYPERSHELL_BIN and a running hypershell daemon"]
fn bash_tool_routes_through_hypershell_sandbox() {
    let binary = PathBuf::from(std::env::var("HYPERSHELL_BIN").expect("HYPERSHELL_BIN"));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    runtime.block_on(async move { run_routing_proof(binary).await });
}

async fn run_routing_proof(binary: PathBuf) {
    let workspace = TempDir::new().expect("workspace");
    let host_mnt = host_mount_namespace();

    let authority = ToolAuthority::new();
    let policy_id = ToolPolicyId::new();
    let host = Arc::new(
        ToolRuntimeHost::new(
            authority.verifier(),
            ToolRuntimeLimits {
                max_json_depth: NonZeroUsize::new(32).unwrap(),
                cancellation_poll: Duration::from_millis(2),
                progress_interval: Duration::from_millis(20),
                governance_timeout: Some(Duration::from_secs(30)),
            },
            tokio::runtime::Handle::current(),
            recorder(),
        )
        .expect("tool runtime host")
        .with_required_before(vec![policy_id.clone()])
        .expect("required before"),
    );
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let runtime_owner = context
        .spawn(
            PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host.clone())
                .expect("prepared tool runtime"),
        )
        .await
        .expect("tool runtime plugin");
    let service = {
        let service = context
            .get::<ToolRuntimeService>()
            .expect("tool runtime service");
        Arc::clone(service.trace(context.clone()).original())
    };

    // 沙箱 provider：配置使能后工具进程的唯一底座（生产装配中由
    // runtime_plugins 的 hypershell_binding 构造同一配置）。
    let sandbox_owner = context
        .plugin(
            HypershellPlugin,
            HypershellConfig {
                binary,
                profile: None,
                policy_source: None,
                workspace: workspace.path().to_owned(),
                poll_timeout_ms: 200,
                max_in_flight: NonZeroUsize::new(8).unwrap(),
                shutdown_grace: Duration::from_secs(5),
            },
        )
        .await
        .expect("hypershell provider plugin");

    let shell_owner = context
        .plugin(
            ShellExecutorPlugin,
            ShellExecutorPluginConfig {
                shell: ShellExecutorConfig {
                    bash: Some(OsString::from("/bin/bash")),
                    powershell: None,
                    termination_grace: Duration::from_millis(500),
                },
                max_in_flight: NonZeroUsize::new(8).unwrap(),
                retirement_observation_timeout: Duration::from_secs(4),
            },
        )
        .await
        .expect("shell executor plugin");
    let rewrite = install_rewriter(&context, authority.root_scope()).await;
    install_before(&context, authority.root_scope(), policy_id.clone()).await;
    let capability = authority.capability();
    let tool_owner = context
        .plugin(
            ShellForegroundPlugin,
            ShellForegroundConfig {
                kind: ShellKind::Bash,
                scope: authority.root_scope(),
                registration: ToolRegistrationOptions::new(
                    ToolRegistrationOwner::new(),
                    ToolSourceId::new("test/sandbox-routing").expect("tool source"),
                ),
                required_capabilities: vec![capability.clone()],
                options: ShellForegroundOptions {
                    cwd: workspace.path().to_owned(),
                    env: Default::default(),
                    output_limit_bytes: NonZeroUsize::new(65_536).unwrap(),
                    powershell_edition: codeagent_plugin_tool_shell::PowerShellEdition::Unknown,
                },
                jobs: None,
                required_rewrite: rewrite,
                required_before: vec![policy_id.clone()],
            },
        )
        .await
        .expect("bash tool plugin");

    // 工具调用：模型视角的一次普通 Bash 调用。
    let access = access_policy(&authority, &capability);
    let mut request = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(30),
        "subject".into(),
    );
    request.session_id = Some("session".into());
    request.cancellation_token = CancellationToken::new();
    let call_context = ToolCallContext::new(request, access).expect("call context");
    let call = ToolCall {
        call_id: "call".into(),
        name: ToolName::new(BASH_TOOL_NAME).expect("tool name"),
        arguments: serde_json::json!({
            "command": format!("readlink /proc/self/ns/mnt && echo {SANDBOX_MARKER}")
        }),
    };
    let invocation = match service.prepare(call, call_context).await.expect("prepare") {
        ToolPreparation::Ready(prepared) => service.invoke(prepared).await.expect("invoke"),
        ToolPreparation::Finished(result) => result,
    };
    let result = match invocation.outcome() {
        Ok(ToolOutcome::Completed(result)) => result,
        other => panic!("expected Completed, got {other:?}"),
    };
    assert!(
        !result.is_error,
        "bash tool failed inside the sandbox: {}",
        result.content
    );
    assert!(
        result.content.contains(SANDBOX_MARKER),
        "marker missing from tool output: {}",
        result.content
    );
    let tool_mnt = result
        .content
        .lines()
        .find_map(|line| line.trim().strip_prefix("mnt:["))
        .map(|rest| format!("mnt:[{rest}"))
        .unwrap_or_default();
    assert!(
        !tool_mnt.is_empty(),
        "no mount namespace in tool output: {}",
        result.content
    );
    assert_ne!(
        tool_mnt, host_mnt,
        "tool ran in the host mount namespace: sandbox routing did NOT happen"
    );

    // 按依赖逆序退休；沙箱插件的回执包含守护进程退出确认。
    assert!(
        tool_owner
            .dispose()
            .await
            .expect("tool dispose")
            .cleanup_failures
            .is_empty()
    );
    assert!(
        shell_owner
            .dispose()
            .await
            .expect("shell dispose")
            .cleanup_failures
            .is_empty()
    );
    assert!(
        sandbox_owner
            .dispose()
            .await
            .expect("sandbox dispose")
            .cleanup_failures
            .is_empty()
    );
    assert!(
        runtime_owner
            .dispose()
            .await
            .expect("runtime dispose")
            .cleanup_failures
            .is_empty()
    );
}

fn host_mount_namespace() -> String {
    let link = std::fs::read_link("/proc/self/ns/mnt").expect("host mount namespace");
    link.to_string_lossy().into_owned()
}

fn recorder() -> observability_service_contracts::OperationRecorder {
    let n = |v| NonZeroUsize::new(v).unwrap();
    OperationRecordsHost::new(OperationRecordLimits {
        max_operations: n(256),
        max_active: n(128),
        max_marks: n(32),
        max_query: n(256),
        max_storage_bytes: n(4 * 1024 * 1024),
    })
    .unwrap()
    .recorder()
}

fn access_policy(authority: &ToolAuthority, capability: &ToolCapability) -> ToolAccessPolicy {
    ToolAccessPolicy::new(
        authority
            .caller(
                "shell-caller".into(),
                "session".into(),
                vec![capability.clone()],
            )
            .expect("caller"),
        authority.root_scope(),
        None,
        Default::default(),
    )
    .expect("access policy")
}

async fn install_rewriter(context: &Context, scope: ScopeKey) -> ToolInputRewriteRegistration {
    let output = Arc::new(Mutex::new(None));
    context
        .plugin(
            CaptureRewriter,
            (scope, bash_rewriter(false), output.clone()),
        )
        .await
        .expect("rewriter plugin");
    output
        .lock()
        .unwrap()
        .take()
        .expect("rewriter registration")
}

async fn install_before(context: &Context, scope: ScopeKey, id: ToolPolicyId) {
    context
        .plugin(CaptureBefore, (scope, id))
        .await
        .expect("before policy plugin");
}

struct CaptureRewriter;
impl Plugin for CaptureRewriter {
    type Config = (
        ScopeKey,
        ToolInputRewriter,
        Arc<Mutex<Option<ToolInputRewriteRegistration>>>,
    );
    type Input = Self::Config;
    type PrepareError = std::convert::Infallible;
    type ApplyError = ToolRuntimeProviderError;
    fn name(&self) -> &str {
        "test.sandbox-capture-rewriter"
    }
    fn prepare(&self, input: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(input)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<ToolRuntimeService>()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let receipt = ToolInputRewriterPlugin::install_owned(
            context,
            &ToolInputRewriterConfig {
                scope: input.0.clone(),
                priority: 0,
                rewriter: input.1.clone(),
            },
        )
        .await?;
        *input.2.lock().unwrap() = Some(receipt);
        Ok(())
    }
}

struct CaptureBefore;
impl Plugin for CaptureBefore {
    type Config = (ScopeKey, ToolPolicyId);
    type Input = Self::Config;
    type PrepareError = std::convert::Infallible;
    type ApplyError = ToolRuntimeProviderError;
    fn name(&self) -> &str {
        "test.sandbox-capture-before"
    }
    fn prepare(&self, input: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(input)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<ToolRuntimeService>()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ToolBeforePolicyPlugin::install_owned(
            context,
            &ToolBeforePolicyConfig {
                id: input.1.clone(),
                scope: input.0.clone(),
                priority: 0,
                middleware: vec![],
                evaluator: Arc::new(|_input: Arc<ToolPolicyInput>| {
                    Box::pin(async move { Ok(PreToolDecision::Allow) })
                }),
            },
        )
        .await?;
        Ok(())
    }
}
