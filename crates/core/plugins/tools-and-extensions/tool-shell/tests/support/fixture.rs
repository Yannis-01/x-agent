#![allow(dead_code)]

use crate::shell_environment::{ShellTestDirectory, programs};
use codeagent_plugin_local_subprocess_executor::{
    LocalSubprocessExecutorPlugin, LocalSubprocessHost, LocalSubprocessHostConfig,
};
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_tool_runtime::{
    ToolBeforePolicyConfig, ToolInputRewriterConfig, ToolInputRewriterPlugin, ToolRuntimeHost,
    ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use codeagent_plugin_tool_shell::{
    PowerShellEdition, ShellExecutorConfig, ShellExecutorPlugin, ShellExecutorPluginConfig,
    ShellForegroundConfig, ShellForegroundOptions, ShellForegroundPlugin,
};
use cordis_plugin_sdk::*;
use core_contracts::{CallContext, CancellationToken};
use observability_service_contracts::OperationRecorder;
use shell_contracts::*;
use std::{
    num::NonZeroUsize,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tool_execution_contracts::*;

pub fn limits() -> ToolRuntimeLimits {
    let n = |v| NonZeroUsize::new(v).unwrap();
    ToolRuntimeLimits {
        max_json_depth: n(32),
        cancellation_poll: Duration::from_millis(2),
        progress_interval: Duration::from_millis(20),
        governance_timeout: Some(Duration::from_secs(2)),
    }
}

pub fn recorder() -> OperationRecorder {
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

pub fn lookup<S: Service>(context: &Context) -> Option<Arc<S>> {
    let service = context.get::<S>().ok()?;
    Some(Arc::clone(service.trace(context.clone()).original()))
}

pub fn registration() -> ToolRegistrationOptions {
    ToolRegistrationOptions::new(
        ToolRegistrationOwner::new(),
        ToolSourceId::new("test/shell").unwrap(),
    )
}

pub fn call(name: &str, arguments: serde_json::Value) -> ToolCall {
    ToolCall {
        call_id: "call".into(),
        name: ToolName::new(name).unwrap(),
        arguments,
    }
}

pub fn result(invocation: &ToolInvocationResult) -> &ToolResult {
    match invocation.outcome() {
        Ok(ToolOutcome::Completed(result)) => result,
        other => panic!("expected Completed, got {other:?}"),
    }
}

pub struct Fixture {
    pub kind: ShellKind,
    pub context: Context,
    pub authority: Arc<ToolAuthority>,
    pub host: Arc<ToolRuntimeHost>,
    pub runtime_owner: FiberHandle,
    pub service: Arc<ToolRuntimeService>,
    pub subprocess_owner: FiberHandle,
    pub shell_owner: FiberHandle,
    pub tool_owner: FiberHandle,
    pub native: LocalSubprocessHost,
    pub options: ShellForegroundOptions,
    pub shell_config: ShellExecutorPluginConfig,
    pub access: ToolAccessPolicy,
    pub capability: ToolCapability,
    pub root: ShellTestDirectory,
    pub policy_id: ToolPolicyId,
    pub decision: Arc<Mutex<PreToolDecision>>,
    pub seen: Arc<Mutex<Vec<Arc<ToolPolicyInput>>>>,
    /// The task registry port handed to the tool, when the test asked for one.
    pub jobs: Option<Arc<dyn task_jobs_contracts::TaskJobs>>,
    /// 工具运行时发出的进度快照，按发布顺序记录。
    pub progress: Arc<Mutex<Vec<tool_execution_contracts::ToolProgress>>>,
    producers: Mutex<Vec<FiberHandle>>,
}

impl Fixture {
    pub async fn new() -> Self {
        Self::configured(ShellKind::Bash, |_, _| {}, Some(PreToolDecision::Allow)).await
    }

    /// Mount the tool with a real task registry so `run_in_background` is accepted.
    pub async fn with_jobs(kind: ShellKind, jobs: Arc<dyn task_jobs_contracts::TaskJobs>) -> Self {
        Self::assemble_with_jobs(
            kind,
            |_, _| {},
            Some(PreToolDecision::Allow),
            true,
            Some(jobs),
        )
        .await
    }

    /// Mount the tool so it requires a before policy that the host never installs.
    pub async fn missing_policy_for(kind: ShellKind) -> Self {
        Self::assemble(kind, |_, _| {}, None, true).await
    }

    /// Mount the tool with a smaller merged-output bound for truncation coverage.
    pub async fn with_output_limit(kind: ShellKind, limit: usize) -> Self {
        Self::assemble(
            kind,
            |options, _| {
                options.output_limit_bytes = NonZeroUsize::new(limit).unwrap();
            },
            Some(PreToolDecision::Allow),
            true,
        )
        .await
    }

    pub async fn configured(
        kind: ShellKind,
        adjust: impl FnOnce(&mut ShellForegroundOptions, &mut ShellExecutorPluginConfig),
        policy: Option<PreToolDecision>,
    ) -> Self {
        let declare = policy.is_some();
        Self::assemble(kind, adjust, policy, declare).await
    }

    async fn assemble(
        kind: ShellKind,
        adjust: impl FnOnce(&mut ShellForegroundOptions, &mut ShellExecutorPluginConfig),
        policy: Option<PreToolDecision>,
        declare_policy: bool,
    ) -> Self {
        Self::assemble_with_jobs(kind, adjust, policy, declare_policy, None).await
    }

    async fn assemble_with_jobs(
        kind: ShellKind,
        adjust: impl FnOnce(&mut ShellForegroundOptions, &mut ShellExecutorPluginConfig),
        policy: Option<PreToolDecision>,
        declare_policy: bool,
        jobs: Option<Arc<dyn task_jobs_contracts::TaskJobs>>,
    ) -> Self {
        let root = ShellTestDirectory::create();
        let policy_id = ToolPolicyId::new();
        let authority = Arc::new(ToolAuthority::new());
        let host_required = if declare_policy {
            vec![policy_id.clone()]
        } else {
            Vec::new()
        };
        let host = Arc::new(
            ToolRuntimeHost::new(
                Arc::clone(&authority),
                limits(),
                tokio::runtime::Handle::current(),
                recorder(),
            )
            .unwrap()
            .with_required_before(host_required)
            .unwrap(),
        );
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let context = runtime.context();
        let runtime_owner = context
            .spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host.clone()).unwrap())
            .await
            .unwrap();
        let service = lookup::<ToolRuntimeService>(&context).unwrap();
        let native = LocalSubprocessHost::new(LocalSubprocessHostConfig {
            capacity: NonZeroUsize::new(8).unwrap(),
            retirement_observation_timeout: Duration::from_secs(5),
            post_kill_confirmation_timeout: Duration::from_secs(3),
        })
        .unwrap();
        let subprocess_owner = context
            .plugin(LocalSubprocessExecutorPlugin, native.executor())
            .await
            .unwrap();
        let programs = programs();
        let mut shell_config = ShellExecutorPluginConfig {
            shell: ShellExecutorConfig {
                bash: programs
                    .iter()
                    .find(|(k, _)| *k == ShellKind::Bash)
                    .map(|(_, p)| p.clone()),
                powershell: programs
                    .iter()
                    .find(|(k, _)| *k == ShellKind::PowerShell)
                    .map(|(_, p)| p.clone()),
                termination_grace: Duration::from_millis(50),
            },
            max_in_flight: NonZeroUsize::new(8).unwrap(),
            retirement_observation_timeout: Duration::from_secs(4),
        };
        let mut options = ShellForegroundOptions {
            cwd: root.path().to_owned(),
            env: Default::default(),
            output_limit_bytes: NonZeroUsize::new(65_536).unwrap(),
            powershell_edition: PowerShellEdition::Unknown,
            powershell_available: false,
            entrypoint: None,
            embedded_search_tools: None,
        };
        adjust(&mut options, &mut shell_config);
        let shell_owner = context
            .plugin(ShellExecutorPlugin, shell_config.clone())
            .await
            .unwrap();
        let rewrite =
            install_rewriter(&context, authority.root_scope(), kind, jobs.is_some()).await;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let decision = Arc::new(Mutex::new(policy.clone().unwrap_or(PreToolDecision::Allow)));
        if policy.is_some() {
            install_before(
                &context,
                authority.root_scope(),
                policy_id.clone(),
                seen.clone(),
                decision.clone(),
            )
            .await;
        }
        let capability = authority.capability();
        let progress = Arc::new(Mutex::new(Vec::new()));
        context
            .plugin(CaptureProgress, progress.clone())
            .await
            .unwrap();
        let required_before = if declare_policy {
            vec![policy_id.clone()]
        } else {
            Vec::new()
        };
        let access = access_policy(&authority, &capability);
        let tool_owner = context
            .plugin(
                ShellForegroundPlugin,
                ShellForegroundConfig {
                    kind,
                    scope: authority.root_scope(),
                    registration: registration(),
                    required_capabilities: vec![capability.clone()],
                    options: options.clone(),
                    jobs: jobs.clone(),
                    required_rewrite: rewrite,
                    required_before,
                },
            )
            .await
            .unwrap();
        Self {
            kind,
            context,
            authority,
            host,
            runtime_owner,
            service,
            subprocess_owner,
            shell_owner,
            tool_owner,
            native,
            options,
            shell_config,
            access,
            capability,
            root,
            policy_id,
            decision,
            seen,
            jobs,
            progress,
            producers: Mutex::new(Vec::new()),
        }
    }
}

fn access_policy(authority: &ToolAuthority, capability: &ToolCapability) -> ToolAccessPolicy {
    ToolAccessPolicy::new(
        authority
            .caller(
                "shell-caller".into(),
                "session".into(),
                vec![capability.clone()],
            )
            .unwrap(),
        authority.root_scope(),
        None,
        Default::default(),
    )
    .unwrap()
}

pub fn call_context(f: &Fixture) -> ToolCallContext {
    call_context_with_token(f, CancellationToken::new())
}

/// Builds a call context whose caller has withheld background permission.
pub fn call_context_without_background(f: &Fixture) -> ToolCallContext {
    let mut request = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(5),
        "subject".into(),
    );
    request.session_id = Some("session".into());
    request.allow_background = false;
    ToolCallContext::new(request, f.access.clone()).unwrap()
}

/// Builds a call context whose cancellation token stays with the test, so a
/// caller-side cancellation can be issued after the process has started.
pub fn call_context_with_token(f: &Fixture, token: CancellationToken) -> ToolCallContext {
    let mut request = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(5),
        "subject".into(),
    );
    request.session_id = Some("session".into());
    request.cancellation_token = token;
    ToolCallContext::new(request, f.access.clone()).unwrap()
}

pub async fn invoke(f: &Fixture, call: ToolCall) -> Arc<ToolInvocationResult> {
    match f.service.prepare(call, call_context(f)).await.unwrap() {
        ToolPreparation::Ready(prepared) => f.service.invoke(prepared).await.unwrap(),
        ToolPreparation::Finished(result) => result,
    }
}

/// Issues the call with the caller's per-call background permission cleared.
pub async fn invoke_without_background(f: &Fixture, call: ToolCall) -> Arc<ToolInvocationResult> {
    match f
        .service
        .prepare(call, call_context_without_background(f))
        .await
        .unwrap()
    {
        ToolPreparation::Ready(prepared) => f.service.invoke(prepared).await.unwrap(),
        ToolPreparation::Finished(result) => result,
    }
}

pub async fn close(f: Fixture) {
    assert!(
        f.tool_owner
            .dispose()
            .await
            .unwrap()
            .cleanup_failures
            .is_empty()
    );
    assert!(
        f.shell_owner
            .dispose()
            .await
            .unwrap()
            .cleanup_failures
            .is_empty()
    );
    assert!(
        f.subprocess_owner
            .dispose()
            .await
            .unwrap()
            .cleanup_failures
            .is_empty()
    );
    assert!(
        f.runtime_owner
            .dispose()
            .await
            .unwrap()
            .cleanup_failures
            .is_empty()
    );
}

async fn install_rewriter(
    context: &Context,
    scope: ScopeKey,
    kind: ShellKind,
    jobs: bool,
) -> ToolInputRewriteRegistration {
    let rewriter = match kind {
        ShellKind::Bash => codeagent_plugin_tool_shell::bash_rewriter(jobs),
        ShellKind::PowerShell => codeagent_plugin_tool_shell::powershell_rewriter(jobs),
    };
    let output = Arc::new(Mutex::new(None));
    context
        .plugin(CaptureRewriter, (scope, rewriter, output.clone()))
        .await
        .unwrap();
    output.lock().unwrap().take().unwrap()
}

async fn install_before(
    context: &Context,
    scope: ScopeKey,
    id: ToolPolicyId,
    seen: Arc<Mutex<Vec<Arc<ToolPolicyInput>>>>,
    decision: Arc<Mutex<PreToolDecision>>,
) -> ToolPolicyId {
    let output = Arc::new(Mutex::new(None));
    context
        .plugin(
            CaptureBefore,
            (scope, id.clone(), seen, decision, output.clone()),
        )
        .await
        .unwrap();
    output.lock().unwrap().take().unwrap()
}

/// 订阅工具进度并按顺序记录快照，供长命令的流式输出测试断言。
struct CaptureProgress;
impl Plugin for CaptureProgress {
    type Config = Arc<Mutex<Vec<tool_execution_contracts::ToolProgress>>>;
    type Input = Self::Config;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;
    fn name(&self) -> &str {
        "test.shell-capture-progress"
    }
    fn prepare(&self, input: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(input)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let sink = Arc::clone(input);
        context
            .on(
                Listener::<tool_execution_contracts::ToolProgressEvent>::observer_sync(
                    move |_, notice| {
                        sink.lock().unwrap().push((*notice.progress).clone());
                        Ok(())
                    },
                )
                .options(ListenerOptions::global()),
            )
            .map_err(std::io::Error::other)?;
        Ok(())
    }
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
    type ApplyError = codeagent_plugin_tool_runtime::ToolRuntimeProviderError;
    fn name(&self) -> &str {
        "test.shell-capture-rewriter"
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
    type Config = (
        ScopeKey,
        ToolPolicyId,
        Arc<Mutex<Vec<Arc<ToolPolicyInput>>>>,
        Arc<Mutex<PreToolDecision>>,
        Arc<Mutex<Option<ToolPolicyId>>>,
    );
    type Input = Self::Config;
    type PrepareError = std::convert::Infallible;
    type ApplyError = codeagent_plugin_tool_runtime::ToolRuntimeProviderError;
    fn name(&self) -> &str {
        "test.shell-capture-before"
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
        let seen = input.2.clone();
        let decision = input.3.clone();
        codeagent_plugin_tool_runtime::ToolBeforePolicyPlugin::install_owned(
            context,
            &ToolBeforePolicyConfig {
                id: input.1.clone(),
                scope: input.0.clone(),
                priority: 0,
                middleware: vec![],
                evaluator: Arc::new(move |input: Arc<ToolPolicyInput>| {
                    seen.lock().unwrap().push(input);
                    let decision = decision.lock().unwrap().clone();
                    Box::pin(async move { Ok(decision) })
                }),
            },
        )
        .await?;
        *input.4.lock().unwrap() = Some(input.1.clone());
        Ok(())
    }
}
