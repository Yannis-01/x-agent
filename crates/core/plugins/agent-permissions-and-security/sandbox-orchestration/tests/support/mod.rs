//! 真实工具运行时下的测试辅助。
#![allow(dead_code)]
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_tool_runtime::{ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin};
use cordis_plugin_sdk::{Context, Plugin, PluginRunContext, PreparedPlugin, Runtime, Service, ServiceVisibility, sdk::PropertyContextExt};
use core_contracts::{AgentId, CallContext, SessionId};
use observability_service_contracts::OperationRecorder;
use permission_contracts::directory_scope::{DirectoryScopeError, QuerySessionDirectoryScope, SessionDirectoryScope, SessionDirectoryScopeService};
use sandbox_execution_contracts::{
    EndReason, Implementation, Mode, SandboxAssessment, SandboxDecision, SandboxProcess,
    SandboxRunOutcome, SandboxRunRequest, SandboxRuntime, SandboxRuntimeService, SandboxStartError,
    SandboxUnavailable,
};
use std::{
    collections::BTreeSet,
    future::Future,
    num::NonZeroUsize,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolBodyOutput, ToolCall, ToolCallContext, ToolCatalog, ToolGateway, ToolName,
    ToolRawOutput, ToolResult,
};

fn limits() -> ToolRuntimeLimits {
    let n = |v| NonZeroUsize::new(v).unwrap();
    ToolRuntimeLimits {
        max_json_depth: n(32),
        cancellation_poll: Duration::from_millis(2),
        progress_interval: Duration::from_millis(20),
        governance_timeout: Some(Duration::from_secs(5)),
    }
}

fn recorder() -> OperationRecorder {
    let n = |v: usize| NonZeroUsize::new(v).unwrap();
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

/// 把一个现成的服务对象发布出去的插件。
pub struct Provide<S: Service + 'static>(pub Arc<S>);

impl<S: Service + 'static> Plugin for Provide<S> {
    type Config = Arc<S>;
    type Input = Arc<S>;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;
    fn name(&self) -> &str {
        S::NAME
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }
    fn inject(&self, _: &Self::Input) -> cordis_plugin_sdk::InjectSpec {
        cordis_plugin_sdk::InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, config: &Self::Input) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::clone(config)).map(|_| ()).map_err(std::io::Error::other)
    }
}

/// 挂载真实的工具运行时。
pub async fn mount_runtime() -> (Runtime, Arc<tool_execution_contracts::ToolRuntimeService>, ToolAuthority) {
    let authority = ToolAuthority::new();
    let host = Arc::new(
        ToolRuntimeHost::new(authority.verifier(), limits(), tokio::runtime::Handle::current(), recorder())
            .unwrap(),
    );
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    root.spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host).unwrap())
        .await
        .unwrap();
    let service = root
        .reflect()
        .get::<tool_execution_contracts::ToolRuntimeService>(ServiceVisibility::Published)
        .ok()
        .flatten()
        .unwrap();
    (runtime, service, authority)
}

/// 会话的目录范围，都放在临时目录下，保证是本机的绝对路径。
pub fn session_scope() -> SessionDirectoryScope {
    SessionDirectoryScope {
        working_directory: work(),
        read_write_roots: vec![work(), extra()],
        read_only_roots: vec![notes()],
    }
}

fn sandbox_test_dir(name: &str) -> PathBuf {
    std::env::temp_dir().join("codeagent-sandbox-test").join(name)
}

/// 会话的工作目录。
pub fn work() -> PathBuf {
    sandbox_test_dir("work")
}

/// 会话的一个额外目录。
pub fn extra() -> PathBuf {
    sandbox_test_dir("extra")
}

/// 会话的一个只读目录。
pub fn notes() -> PathBuf {
    sandbox_test_dir("notes")
}

/// 发布会话目录范围：工作目录和可读写目录都是 `/work`、`/extra`。
pub async fn mount_scope(root: &Context) {
    struct Fixed;
    impl QuerySessionDirectoryScope for Fixed {
        fn session_directory_scope<'a>(
            &'a self,
            _session_id: &'a str,
        ) -> permission_contracts::BoxFuture<'a, Result<SessionDirectoryScope, DirectoryScopeError>> {
            Box::pin(async move { Ok(session_scope()) })
        }
    }
    let service = Arc::new(SessionDirectoryScopeService::new(Arc::new(Fixed)));
    root.spawn(PreparedPlugin::prepare(Provide(Arc::clone(&service)), service).unwrap())
        .await
        .unwrap();
}

/// 由测试决定评估结果的沙箱运行时。
pub struct FakeRuntime {
    pub assessment: Mutex<Result<SandboxAssessment, SandboxUnavailable>>,
    pub assessments: std::sync::atomic::AtomicUsize,
    pub runs: std::sync::atomic::AtomicUsize,
    pub last_restrictions: Mutex<Option<sandbox_execution_contracts::Restrictions>>,
    pub last_decision: Mutex<Option<SandboxDecision>>,
}

impl FakeRuntime {
    pub fn available() -> Arc<Self> {
        Arc::new(Self {
            assessment: Mutex::new(Ok(SandboxAssessment {
                implementation: Implementation::WinRestricted,
                required_mode: Some(Mode::Unelevated),
                required_mode_available: true,
                unsupported: vec![],
            })),
            assessments: Default::default(),
            runs: Default::default(),
            last_restrictions: Mutex::new(None),
            last_decision: Mutex::new(None),
        })
    }

    pub fn unavailable() -> Arc<Self> {
        Arc::new(Self {
            assessment: Mutex::new(Err(SandboxUnavailable::NotInstalled)),
            assessments: Default::default(),
            runs: Default::default(),
            last_restrictions: Mutex::new(None),
            last_decision: Mutex::new(None),
        })
    }
}

/// 参数里的命令文本：Bash 的最后一段是固定标记 `codeagent-shell`，命令在它之前。
fn script_of(argv: &[std::ffi::OsString]) -> String {
    let words: Vec<String> = argv.iter().map(|value| value.to_string_lossy().into_owned()).collect();
    words
        .split_last()
        .filter(|(last, _)| last.as_str() == "codeagent-shell")
        .and_then(|(_, rest)| rest.last().cloned())
        .or_else(|| words.last().cloned())
        .unwrap_or_default()
}

/// 立即结束的沙箱运行：标准输出是 `sandbox:` 加上命令本身。
struct Echoed(String);

impl SandboxProcess for Echoed {
    fn wait(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<SandboxRunOutcome, SandboxStartError>> + Send + '_>> {
        Box::pin(async move {
            Ok(SandboxRunOutcome {
                exit_code: Some(0),
                stdout: self.0.clone().into_bytes(),
                stderr: Vec::new(),
                truncated: false,
                timed_out: false,
                cancelled: false,
                end_reason: Some(EndReason::Exited),
                elapsed_ms: Some(1),
                reaped: Some(true),
                job_id: Some("job-1".into()),
            })
        })
    }
}

impl SandboxRuntime for FakeRuntime {
    fn assess(
        &self,
        _request: Arc<SandboxRunRequest>,
    ) -> Pin<Box<dyn Future<Output = Result<SandboxAssessment, SandboxUnavailable>> + Send + '_>> {
        self.assessments
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let assessment = self.assessment.lock().unwrap().clone();
        Box::pin(async move { assessment })
    }

    fn run(
        &self,
        request: Arc<SandboxRunRequest>,
        decision: SandboxDecision,
    ) -> sandbox_execution_contracts::RunFuture<'_> {
        self.runs.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        *self.last_restrictions.lock().unwrap() = Some(request.restrictions.clone());
        *self.last_decision.lock().unwrap() = Some(decision);
        let echoed = script_of(&request.argv);
        Box::pin(async move { Ok(Box::new(Echoed(format!("sandbox:{echoed}"))) as Box<dyn SandboxProcess>) })
    }
}

/// 发布沙箱运行时。
pub async fn mount_runtime_service(root: &Context, runtime: Arc<FakeRuntime>) {
    let service = Arc::new(SandboxRuntimeService::from_shared(runtime));
    root.spawn(PreparedPlugin::prepare(Provide(Arc::clone(&service)), service).unwrap())
        .await
        .unwrap();
}

/// 挂载沙箱业务插件。
pub async fn mount_orchestration(root: &Context) {
    let config = codeagent_plugin_sandbox_orchestration::SandboxOrchestrationConfig {
        env: Default::default(),
        output_limit_bytes: NonZeroUsize::new(4096).unwrap(),
        max_in_flight: NonZeroUsize::new(8).unwrap(),
    };
    root.spawn(PreparedPlugin::prepare(
        codeagent_plugin_sandbox_orchestration::SandboxOrchestrationPlugin,
        config,
    )
    .unwrap())
    .await
    .unwrap();
}

/// 调用方是会话 s 的 agent。
pub fn call_context(authority: &ToolAuthority) -> ToolCallContext {
    let caller = authority
        .caller(
            AgentId::from("agent".to_owned()),
            SessionId::from("s".to_owned()),
            Vec::new(),
        )
        .unwrap();
    let access = ToolAccessPolicy::new(caller, authority.root_scope(), None, BTreeSet::new()).unwrap();
    let mut request = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(10),
        "alice".into(),
    );
    request.session_id = Some(SessionId::from("s".to_owned()));
    ToolCallContext::new(request, access).unwrap()
}

/// 名为 `name` 的工具：它自己执行时返回 `outside`。
pub fn tool(name: &str) -> tool_execution_contracts::ToolDefinition {
    let executor: tool_execution_contracts::ToolExecutor = Arc::new(|_execution| {
        Box::pin(async move {
            Ok(ToolBodyOutput::Produced(ToolRawOutput::new(
                serde_json::json!("outside"),
            )))
        })
    });
    tool_execution_contracts::ToolDefinition::new(
        ToolName::new(name).unwrap(),
        "A command tool for tests",
        serde_json::json!({"type": "object"}),
        Vec::new(),
        None,
        executor,
        Arc::new(|raw: &ToolRawOutput| {
            Ok(ToolResult {
                // 与真实的命令工具一致：沙箱返回的是 ShellToolOutput，取其中的标准输出；
                // 工具自己执行时返回一个字符串。
                content: raw
                    .value()
                    .get("stdout")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| raw.value().as_str().map(str::to_owned))
                    .unwrap_or_default(),
                structured: Some(raw.value().clone()),
                is_error: false,
                truncated: false,
            })
        }),
    )
    .unwrap()
}

pub fn call(name: &str, id: &str, arguments: serde_json::Value) -> ToolCall {
    ToolCall {
        call_id: core_contracts::ToolCallId::from(id.to_owned()),
        name: ToolName::new(name).unwrap(),
        arguments,
    }
}

/// 调用工具并返回完整的结果，包括随结果返回的说明。
pub async fn invoke_result(
    service: &Arc<tool_execution_contracts::ToolRuntimeService>,
    call: ToolCall,
    context: ToolCallContext,
) -> Arc<tool_execution_contracts::ToolInvocationResult> {
    use tool_execution_contracts::ToolPreparation;
    match service.prepare(call, context).await.unwrap() {
        ToolPreparation::Ready(prepared) => service.invoke(prepared).await.unwrap(),
        ToolPreparation::Finished(result) => result,
    }
}

/// 调用工具并返回它的文本结果，或者说明调用没有完成。
pub async fn invoke(
    service: &Arc<tool_execution_contracts::ToolRuntimeService>,
    call: ToolCall,
    context: ToolCallContext,
) -> String {
    use tool_execution_contracts::ToolOutcome;
    let result = invoke_result(service, call, context).await;
    match result.outcome() {
        Ok(ToolOutcome::Completed(result)) => result.content.clone(),
        Ok(other) => format!("not completed: {other:?}"),
        Err(error) => format!("failed: {error:?}"),
    }
}