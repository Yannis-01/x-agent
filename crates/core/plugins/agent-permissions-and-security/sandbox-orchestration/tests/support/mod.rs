//! 在真实的 Cordis 运行时上验证业务插件对“创建进程”事件的回答。
#![allow(dead_code)]
use cordis_plugin_sdk::{
    Context, EventRouting, Plugin, PluginRunContext, PreparedPlugin, Runtime, Service,
};
use permission_contracts::directory_scope::{
    DirectoryScopeError, QuerySessionDirectoryScope, SessionDirectoryScope,
    SessionDirectoryScopeService,
};
use sandbox_execution_contracts::{
    EndReason, Implementation, Mode, SandboxAssessment, SandboxDecision, SandboxProcess,
    SandboxRunOutcome, SandboxRunRequest, SandboxRuntime, SandboxRuntimeService, SandboxStartError,
    SandboxUnavailable,
};
use shell_contracts::{ShellKind, ShellSpawnEvent, ShellSpawnOutput, ShellSpawnRequest};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

/// 发布一个现成服务的插件。
struct Provide<S: Service + 'static>(Arc<S>);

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
    async fn apply(
        &self,
        ctx: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::clone(config))
            .map(|_| ())
            .map_err(std::io::Error::other)
    }
}

pub fn config(
    max_in_flight: usize,
) -> codeagent_plugin_sandbox_orchestration::SandboxOrchestrationConfig {
    let nonzero = |v| std::num::NonZeroUsize::new(v).unwrap();
    codeagent_plugin_sandbox_orchestration::SandboxOrchestrationConfig {
        output_limit_bytes: nonzero(4096),
        max_in_flight: nonzero(max_in_flight),
    }
}

/// 挂载一个空的运行时。
pub async fn mount() -> Runtime {
    Runtime::new(tokio::runtime::Handle::current())
}

/// 挂载业务插件；返回它的句柄，测试结束前一直持有。
pub async fn mount_orchestration(
    runtime: &Runtime,
    max_in_flight: usize,
) -> cordis_plugin_sdk::FiberHandle {
    runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                codeagent_plugin_sandbox_orchestration::SandboxOrchestrationPlugin,
                config(max_in_flight),
            )
            .unwrap(),
        )
        .await
        .unwrap()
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
    std::env::temp_dir()
        .join("codeagent-sandbox-test")
        .join(name)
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

/// 发布会话目录范围：工作目录和可读写目录分别是临时目录下的 `work` 和 `extra`。
pub async fn mount_scope(root: &Context) {
    struct Fixed;
    impl QuerySessionDirectoryScope for Fixed {
        fn session_directory_scope<'a>(
            &'a self,
            _session_id: &'a str,
        ) -> permission_contracts::BoxFuture<'a, Result<SessionDirectoryScope, DirectoryScopeError>>
        {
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
    /// What `run` answers once it has been called.
    pub start: Mutex<Option<SandboxStartError>>,
    /// Commands that hold their slot until this is released.
    pub hold: Option<Arc<Hold>>,
    pub assessments: AtomicUsize,
    pub runs: AtomicUsize,
    pub last_request: Mutex<Option<SandboxRunRequest>>,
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
            assessments: AtomicUsize::new(0),
            start: Mutex::new(None),
            hold: None,
            runs: AtomicUsize::new(0),
            last_request: Mutex::new(None),
            last_decision: Mutex::new(None),
        })
    }

    pub fn unavailable() -> Arc<Self> {
        Arc::new(Self {
            assessment: Mutex::new(Err(SandboxUnavailable::NotInstalled)),
            assessments: AtomicUsize::new(0),
            start: Mutex::new(None),
            hold: None,
            runs: AtomicUsize::new(0),
            last_request: Mutex::new(None),
            last_decision: Mutex::new(None),
        })
    }

    /// 每条命令都挂起，直到测试放行；用于验证名额在命令结束后才释放。
    pub fn holding() -> Arc<Self> {
        Arc::new(Self {
            assessment: Mutex::new(Ok(SandboxAssessment {
                implementation: Implementation::WinRestricted,
                required_mode: Some(Mode::Unelevated),
                required_mode_available: true,
                unsupported: vec![],
            })),
            assessments: AtomicUsize::new(0),
            start: Mutex::new(None),
            hold: Some(Arc::new(Hold::default())),
            runs: AtomicUsize::new(0),
            last_request: Mutex::new(None),
            last_decision: Mutex::new(None),
        })
    }

    /// 放行被 `holding` 挂起的命令。
    pub fn release(&self) {
        self.hold.as_ref().expect("not a holding runtime").release();
    }

    pub fn runs(&self) -> usize {
        self.runs.load(Ordering::Acquire)
    }

    pub fn assessments(&self) -> usize {
        self.assessments.load(Ordering::Acquire)
    }

    /// The plugin that reports the elevated mode as unavailable.
    pub fn mode_unavailable(self: &Arc<Self>) -> Arc<Self> {
        *self.assessment.lock().unwrap() = Err(SandboxUnavailable::ModeUnavailable(Mode::Elevated));
        Arc::clone(self)
    }
}

/// 释放信号：先释放后等待也能收到，不会丢。
#[derive(Default)]
pub struct Hold {
    released: AtomicBool,
    notify: tokio::sync::Notify,
}

impl Hold {
    async fn wait(&self) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.released.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }

    fn release(&self) {
        self.released.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }
}

/// 一条沙箱命令：标准输出是 `sandbox:` 加上命令本身。带放行信号时，它
/// 一直挂起到测试放行为止。
struct Echoed(String, Option<Arc<Hold>>);

impl SandboxProcess for Echoed {
    fn wait(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<SandboxRunOutcome, SandboxStartError>> + Send + '_>>
    {
        Box::pin(async move {
            if let Some(hold) = &self.1 {
                hold.wait().await;
            }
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

    fn terminate(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<SandboxRunOutcome, SandboxStartError>> + Send + '_>>
    {
        Box::pin(async move { self.wait().await })
    }
}

impl SandboxRuntime for FakeRuntime {
    fn assess(
        &self,
        _request: Arc<SandboxRunRequest>,
    ) -> Pin<Box<dyn Future<Output = Result<SandboxAssessment, SandboxUnavailable>> + Send + '_>>
    {
        self.assessments.fetch_add(1, Ordering::AcqRel);
        let assessment = self.assessment.lock().unwrap().clone();
        Box::pin(async move { assessment })
    }

    fn run(
        &self,
        request: Arc<SandboxRunRequest>,
        decision: SandboxDecision,
    ) -> sandbox_execution_contracts::RunFuture<'_> {
        self.runs.fetch_add(1, Ordering::AcqRel);
        // Bash 参数里，固定标记 `codeagent-shell` 之前的那一段就是命令。
        let command = request
            .argv
            .iter()
            .map(|value| value.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .split_last()
            .filter(|(last, _)| last.as_str() == "codeagent-shell")
            .and_then(|(_, rest)| rest.last().cloned())
            .unwrap_or_default();
        *self.last_request.lock().unwrap() = Some((*request).clone());
        *self.last_decision.lock().unwrap() = Some(decision);
        if let Some(error) = self.start.lock().unwrap().clone() {
            return Box::pin(async move { Err(error) });
        }
        Box::pin(async move {
            let hold = self.hold.clone();
            Ok(Box::new(Echoed(format!("sandbox:{command}"), hold)) as Box<dyn SandboxProcess>)
        })
    }
}

/// 发布一个沙箱运行时。
pub async fn mount_runtime_service(root: &Context, runtime: Arc<FakeRuntime>) {
    let service = Arc::new(SandboxRuntimeService::from_shared(runtime));
    root.spawn(PreparedPlugin::prepare(Provide(Arc::clone(&service)), service).unwrap())
        .await
        .unwrap();
}

/// 后台任务的输出文件所在的文件夹，与任务登记处一样事先建好。
pub fn task_output_directory() -> PathBuf {
    let directory = sandbox_test_dir("task-output");
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

/// 一次创建进程的请求，按命令工具发出的样子组织。
pub fn spawn(command: &str, background: bool) -> ShellSpawnRequest {
    let output = if background {
        ShellSpawnOutput::File {
            path: task_output_directory().join("output"),
        }
    } else {
        ShellSpawnOutput::Capture { max_bytes: 4096 }
    };
    ShellSpawnRequest {
        kind: ShellKind::Bash,
        program: sandbox_test_dir("programs").join("bash"),
        args: ["--noprofile", "--norc", "-c", "--"]
            .iter()
            .map(OsString::from)
            .chain([OsString::from(command), OsString::from("codeagent-shell")])
            .collect(),
        cwd: work(),
        env: BTreeMap::from([(OsString::from("HOME"), Some(OsString::from("/home/me")))]),
        // A background process has no foreground deadline.
        timeout: (!background).then(|| Duration::from_secs(5)),
        output,
        cancellation: core_contracts::CancellationToken::new(),
        origin: shell_contracts::ShellCallOrigin {
            session_id: Some("session".into()),
            tool_call_id: Some("call-1".into()),
            ..Default::default()
        },
    }
}

/// 一次创建进程请求的回答。`local` 表示请求走到了命令工具自己的启动方式。
pub struct Answer {
    pub answer: Result<shell_contracts::ShellSandboxReturn, cordis_plugin_sdk::DispatchError>,
    pub local: bool,
}

/// 回答是一个被拒绝的命令：退出码 126，原因在标准错误里。
pub fn refused(answer: &Answer) -> String {
    match &answer.answer {
        Ok(shell_contracts::ShellSandboxReturn::Finished(outcome))
            if outcome.exit_code
                == Some(codeagent_plugin_sandbox_orchestration::REFUSED_EXIT_CODE) =>
        {
            outcome.stderr.clone()
        }
        other => panic!("the command was not refused: {other:?}"),
    }
}

/// 把一次创建进程请求发给运行时里的监听方，方式与命令工具相同。
pub async fn offer(context: &Context, request: ShellSpawnRequest) -> Answer {
    let local = Arc::new(AtomicBool::new(false));
    let reached = Arc::clone(&local);
    let answer = context
        .with_event_routing(EventRouting::Broadcast)
        .waterfall::<ShellSpawnEvent, _, _>(request, move |_request| {
            let reached = Arc::clone(&reached);
            async move {
                reached.store(true, Ordering::Release);
                // 命令工具自己的启动方式；这里不需要真的启动进程。
                Err(cordis_plugin_sdk::CallbackError::new("started locally"))
            }
        })
        .await;
    Answer {
        answer,
        local: local.load(Ordering::Acquire),
    }
}
