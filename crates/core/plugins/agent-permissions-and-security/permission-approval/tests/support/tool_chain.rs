//! 把真实的工具插件、工具运行时、权限插件和审批插件装进同一个 Cordis 运行时。
//! 工具调用从工具运行时的公开接口进入，依次经过工具自己的改写和执行前检查、权限插件的权限判断、
//! 审批插件的询问处理，最后回到工具执行；这里不替换链路上的任何一环。
use super::permission_evaluate::scope;
use codeagent_plugin_configuration_and_feature_flags::SettingsPlugin;
use codeagent_plugin_fs::{FileSystemConfig, FileSystemPlugin};
use codeagent_plugin_local_subprocess_executor::{
    LocalSubprocessExecutorPlugin, LocalSubprocessHost, LocalSubprocessHostConfig,
};
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_permission::contracts::permission::DecisionVote;
use codeagent_plugin_permission::contracts::permission::ManageSessionPermissionMode;
use codeagent_plugin_permission::contracts::permission::{
    AddAdditionalDirectory, ManageAdditionalDirectories,
};
use codeagent_plugin_permission::contracts::permission_rules::{
    PermissionRuleSource, RuleChange, RuleManagement, RuleSpec,
};
use codeagent_plugin_permission::contracts::services::permission::{
    AdditionalDirectoriesService, SessionPermissionModeService,
};
use codeagent_plugin_permission::contracts::services::permission_rules::RuleManagementService;
use codeagent_plugin_permission::{PermissionConfig, PermissionEvaluatePlugin};
use codeagent_plugin_permission_approval::contracts::permission_approval::*;
use codeagent_plugin_permission_approval::contracts::services::permission_approval::PermissionApprovalService;
use codeagent_plugin_permission_approval::{ApprovalConfig, PermissionApprovalPlugin};
use codeagent_plugin_tool_fs::{
    EditConfig, EditPlugin, KiaFileDecision, KiaFileInterceptor, KiaFileVerdict, KiaFilesFuture,
    KiaFilesRequest, ReadUtf8Config, ReadUtf8Options, ReadUtf8Plugin, WriteConfig, WriteOptions,
    WritePlugin, edit_before, edit_rewriter, read_utf8_before, read_utf8_rewriter, write_before,
    write_rewriter,
};
use codeagent_plugin_tool_runtime::{
    ToolBeforePolicyConfig, ToolBeforePolicyPlugin, ToolInputRewriterConfig,
    ToolInputRewriterPlugin, ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderError,
    ToolRuntimeProviderPlugin,
};
use codeagent_plugin_tool_shell::{
    ShellExecutorConfig, ShellExecutorPlugin, ShellExecutorPluginConfig, ShellForegroundConfig,
    ShellForegroundOptions, ShellForegroundPlugin, bash_rewriter, powershell_rewriter,
};
use cordis_plugin_sdk::{
    Context, GenerationCancellation, InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime,
    ServiceVisibility, sdk::PropertyContextExt,
};
use core_contracts::{AgentId, CallContext, SessionId, ToolCallId};
use observability_service_contracts::OperationRecorder;
use serde_json::{Value, json};
use shell_contracts::ShellKind;
use std::{
    collections::BTreeSet,
    convert::Infallible,
    ffi::OsString,
    num::NonZeroUsize,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tokio::task::JoinHandle;
use tool_execution_contracts::{
    ScopeKey, ToolAccessPolicy, ToolAuthority, ToolBeforeEvaluator, ToolCall, ToolCallContext,
    ToolGateway, ToolInputRewriteRegistration, ToolInputRewriter, ToolInvocationResult,
    ToolOutcome, ToolPolicyId, ToolPreparation, ToolRegistrationOptions, ToolRegistrationOwner,
    ToolRegistrationReference, ToolResult, ToolRuntimeService, ToolSourceId,
};

fn limits() -> ToolRuntimeLimits {
    let n = |v| NonZeroUsize::new(v).unwrap();
    ToolRuntimeLimits {
        max_json_depth: n(32),
        cancellation_poll: Duration::from_millis(2),
        progress_interval: Duration::from_millis(20),
        governance_timeout: Some(Duration::from_secs(2)),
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

/// 文件工具的 KIA 入口。这条链路验证的是权限和审批，所有文件都放行。
struct PassKia;
impl KiaFileInterceptor for PassKia {
    fn intercept_files(&self, request: KiaFilesRequest) -> KiaFilesFuture<'_> {
        Box::pin(async move {
            let decisions = request
                .files
                .into_iter()
                .enumerate()
                .map(|(index, path)| KiaFileDecision {
                    input_index: index,
                    verdict: KiaFileVerdict::Pass,
                    path,
                })
                .collect();
            Ok(decisions)
        })
    }
}

/// 找到本机真实的 Shell 程序；Windows 上 Bash 随 Git 安装，PowerShell 用系统自带的 5.1。
fn shell_program(kind: ShellKind) -> OsString {
    let directories = std::env::var_os("PATH")
        .map(|path| {
            std::env::split_paths(&path)
                .filter(|directory| directory.is_absolute())
                .collect::<Vec<PathBuf>>()
        })
        .unwrap_or_default();
    match kind {
        ShellKind::Bash => {
            #[cfg(windows)]
            {
                directories
                    .iter()
                    .filter_map(|directory| {
                        if !directory.join("git.exe").is_file() {
                            return None;
                        }
                        let bash = directory.parent()?.join("bin/bash.exe");
                        bash.is_file().then(|| bash.into_os_string())
                    })
                    .next()
                    .expect("real Git Bash must be installed for the tool permission approval chain suite")
            }
            #[cfg(not(windows))]
            {
                directories
                    .iter()
                    .map(|directory| directory.join("bash"))
                    .chain([PathBuf::from("/bin/bash"), PathBuf::from("/usr/bin/bash")])
                    .find(|path| path.is_file())
                    .expect(
                        "real Bash must be installed for the tool permission approval chain suite",
                    )
                    .into_os_string()
            }
        }
        ShellKind::PowerShell => {
            #[cfg(windows)]
            {
                let powershell = PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot"))
                    .join("System32/WindowsPowerShell/v1.0/powershell.exe");
                assert!(powershell.is_file(), "real Windows PowerShell 5.1 required");
                powershell.into_os_string()
            }
            #[cfg(not(windows))]
            {
                directories
                    .iter()
                    .map(|directory| directory.join("pwsh"))
                    .find(|path| path.is_file())
                    .expect("real PowerShell must be installed for the tool permission approval chain suite")
                    .into_os_string()
            }
        }
    }
}
/// 在自己的 Cordis 代次里登记一个入参改写器，并把登记凭证交出来。
struct CaptureRewriter;
impl Plugin for CaptureRewriter {
    type Config = (
        ScopeKey,
        ToolInputRewriter,
        Arc<Mutex<Option<ToolInputRewriteRegistration>>>,
    );
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ToolRuntimeProviderError;
    fn name(&self) -> &str {
        "test.chain-rewriter"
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

/// 在自己的 Cordis 代次里登记一个执行前检查；登记后返回它的策略标识。
struct CaptureBefore;
impl Plugin for CaptureBefore {
    type Config = (
        ScopeKey,
        ToolPolicyId,
        Arc<dyn Fn(GenerationCancellation) -> ToolBeforeEvaluator + Send + Sync>,
        Arc<Mutex<Option<ToolPolicyId>>>,
    );
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ToolRuntimeProviderError;
    fn name(&self) -> &str {
        "test.chain-before"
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
        let owner = context.cancellation();
        ToolBeforePolicyPlugin::install_owned(
            context,
            &ToolBeforePolicyConfig {
                id: input.1.clone(),
                scope: input.0.clone(),
                priority: 0,
                middleware: vec![],
                evaluator: (input.2)(owner),
            },
        )
        .await?;
        *input.3.lock().unwrap() = Some(input.1.clone());
        Ok(())
    }
}
async fn install_rewriter(
    root: &Context,
    scope: ScopeKey,
    rewriter: ToolInputRewriter,
) -> ToolInputRewriteRegistration {
    let output = Arc::new(Mutex::new(None));
    root.plugin(CaptureRewriter, (scope, rewriter, output.clone()))
        .await
        .unwrap();
    output.lock().unwrap().take().unwrap()
}

async fn install_before(
    root: &Context,
    scope: ScopeKey,
    evaluator: impl Fn(GenerationCancellation) -> ToolBeforeEvaluator + Clone + Send + Sync + 'static,
) -> ToolPolicyId {
    let output = Arc::new(Mutex::new(None));
    root.plugin(
        CaptureBefore,
        (
            scope,
            ToolPolicyId::new(),
            Arc::new(evaluator),
            output.clone(),
        ),
    )
    .await
    .unwrap();
    output.lock().unwrap().take().unwrap()
}

/// 每个工具用自己的来源标识登记；工具运行时按来源区分登记，不能共用。
fn registration(tool: &str) -> ToolRegistrationOptions {
    ToolRegistrationOptions::new(
        ToolRegistrationOwner::new(),
        ToolSourceId::new(format!("test/chain/{tool}")).unwrap(),
    )
}

/// 挂载 Read：它的改写器把相对路径展开成绝对路径，目录授权由权限模块判断。
async fn mount_read(
    root: &Context,
    scope: ScopeKey,
    directory: &std::path::Path,
    kia: Arc<dyn KiaFileInterceptor>,
) {
    let options = ReadUtf8Options::new(directory.to_path_buf());
    let rewrite = install_rewriter(root, scope.clone(), read_utf8_rewriter(options.clone())).await;
    let reference: Arc<OnceLock<ToolRegistrationReference>> = Arc::new(OnceLock::new());
    let before = {
        let (options, kia, reference) = (options.clone(), kia.clone(), reference.clone());
        install_before(root, scope.clone(), move |owner| {
            read_utf8_before(options.clone(), kia.clone(), owner, reference.clone())
        })
        .await
    };
    root.plugin(
        ReadUtf8Plugin,
        ReadUtf8Config {
            scope,
            registration: registration("read"),
            required_capabilities: vec![],
            options,
            required_rewrite: rewrite,
            required_before: before,
            registration_ref: reference,
            kia,
        },
    )
    .await
    .unwrap();
}

/// 挂载 Write：改写器展开路径，执行前检查写目录授权。
async fn mount_write(
    root: &Context,
    scope: ScopeKey,
    options: WriteOptions,
    kia: Arc<dyn KiaFileInterceptor>,
) {
    let rewrite = install_rewriter(root, scope.clone(), write_rewriter(options.clone())).await;
    let reference: Arc<OnceLock<ToolRegistrationReference>> = Arc::new(OnceLock::new());
    let before = {
        let (options, kia, reference) = (options.clone(), kia.clone(), reference.clone());
        install_before(root, scope.clone(), move |owner| {
            write_before(options.clone(), kia.clone(), owner, reference.clone())
        })
        .await
    };
    root.plugin(
        WritePlugin,
        WriteConfig {
            scope,
            registration: registration("write"),
            required_capabilities: vec![],
            options,
            required_rewrite: rewrite,
            required_before: before,
            registration_ref: reference,
            kia,
        },
    )
    .await
    .unwrap();
}

/// 挂载 Edit：和 Write 共用写目录的配置。
async fn mount_edit(
    root: &Context,
    scope: ScopeKey,
    options: WriteOptions,
    kia: Arc<dyn KiaFileInterceptor>,
) {
    let rewrite = install_rewriter(root, scope.clone(), edit_rewriter(options.clone())).await;
    let reference: Arc<OnceLock<ToolRegistrationReference>> = Arc::new(OnceLock::new());
    let before = {
        let (options, kia, reference) = (options.clone(), kia.clone(), reference.clone());
        install_before(root, scope.clone(), move |owner| {
            edit_before(options.clone(), kia.clone(), owner, reference.clone())
        })
        .await
    };
    root.plugin(
        EditPlugin,
        EditConfig {
            scope,
            registration: registration("edit"),
            required_capabilities: vec![],
            options,
            required_rewrite: rewrite,
            required_before: before,
            registration_ref: reference,
            kia,
        },
    )
    .await
    .unwrap();
}

/// 挂载指定的 Shell 工具：本机子进程执行器、Shell 服务和各个前台工具；
/// 返回持有子进程资源的宿主。
async fn mount_shells(
    root: &Context,
    scope: ScopeKey,
    directory: &std::path::Path,
    shells: &[ShellKind],
) -> LocalSubprocessHost {
    let native = LocalSubprocessHost::new(LocalSubprocessHostConfig {
        capacity: NonZeroUsize::new(8).unwrap(),
        retirement_observation_timeout: Duration::from_secs(5),
        post_kill_confirmation_timeout: Duration::from_secs(3),
    })
    .unwrap();
    root.plugin(LocalSubprocessExecutorPlugin, native.executor())
        .await
        .unwrap();
    let program = |kind: ShellKind| shells.contains(&kind).then(|| shell_program(kind));
    root.plugin(
        ShellExecutorPlugin,
        ShellExecutorPluginConfig {
            shell: ShellExecutorConfig {
                bash: program(ShellKind::Bash),
                powershell: program(ShellKind::PowerShell),
                termination_grace: Duration::from_millis(50),
            },
            max_in_flight: NonZeroUsize::new(8).unwrap(),
            retirement_observation_timeout: Duration::from_secs(4),
        },
    )
    .await
    .unwrap();
    for kind in shells {
        let (tool, rewriter) = match kind {
            ShellKind::Bash => ("bash", bash_rewriter(false)),
            ShellKind::PowerShell => ("powershell", powershell_rewriter(false)),
        };
        let rewrite = install_rewriter(root, scope.clone(), rewriter).await;
        root.plugin(
            ShellForegroundPlugin,
            ShellForegroundConfig {
                kind: kind.clone(),
                scope: scope.clone(),
                registration: registration(tool),
                required_capabilities: vec![],
                options: ShellForegroundOptions {
                    cwd: directory.to_path_buf(),
                    env: Default::default(),
                    output_limit_bytes: NonZeroUsize::new(65_536).unwrap(),
                    powershell_edition: codeagent_plugin_tool_shell::PowerShellEdition::Unknown,
                    powershell_available: false,
                    entrypoint: None,
                    embedded_search_tools: None,
                },
                jobs: None,
                required_rewrite: rewrite,
                required_before: vec![],
            },
        )
        .await
        .unwrap();
    }
    native
}

/// 一次工具调用的最终结果：执行完成，或者被链路上的某一环拒绝。
#[derive(Debug)]
pub enum Verdict {
    Completed(ToolResult),
    Denied { reason: String },
}

/// 装配好的整条链路。调用方是会话 `s` 的 `alice`，工作区是 `w`，工作目录是一个临时目录。
pub struct Chain {
    pub runtime: Runtime,
    pub root: Context,
    pub service: Arc<ToolRuntimeService>,
    pub authority: Arc<ToolAuthority>,
    pub workspace: PathBuf,
    pub settings_root: PathBuf,
    // 宿主拥有本机子进程资源，必须活到所有测试调用结束。
    _native: Option<LocalSubprocessHost>,
    _environment: cordis_plugin_sdk::FiberHandle,
    _workspace: TempDir,
    _settings: TempDir,
}

/// 这条链路上可以挂载的工具。
impl Chain {
    /// 挂载全部工具。
    pub async fn mount() -> Self {
        Self::mount_with(PermissionConfig::default()).await
    }

    /// 挂载全部工具，并允许调整权限插件的配置。
    ///
    /// 几个带入参改写的工具同时挂载时目前不能共用一个运行时，见用例文件开头的说明。
    pub async fn mount_with(permission: PermissionConfig) -> Self {
        Self::mount_tools(permission, &["read", "write", "edit", "bash", "powershell"]).await
    }

    /// 只挂载一个真实工具。
    pub async fn mount_tool(tool: &str) -> Self {
        Self::mount_tools(PermissionConfig::default(), &[tool]).await
    }

    /// 只挂载指定的工具；工作目录和工具授权范围总是由这里填入。
    pub async fn mount_tools(permission: PermissionConfig, tools: &[&str]) -> Self {
        Self::mount_tools_with_launch(
            permission,
            tools,
            core_runtime_services::LaunchMode::Interactive,
        )
        .await
    }

    /// 只挂载指定的工具，并按给定的启动方式装配；非交互启动时需要确认的操作直接拒绝。
    pub async fn mount_tools_with_launch(
        permission: PermissionConfig,
        tools: &[&str],
        launch: core_runtime_services::LaunchMode,
    ) -> Self {
        let workspace = tempfile::tempdir().unwrap();
        let settings = tempfile::tempdir().unwrap();
        let directory = workspace.path().to_path_buf();
        let settings_root = settings.path().to_path_buf();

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
        let root = runtime.context();
        super::permission_evaluate::mount_launch_mode(&root, launch).await;
        let environment = super::permission_evaluate::mount_environment(&root).await;
        root.spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host).unwrap())
            .await
            .unwrap();
        let service = root
            .reflect()
            .get::<ToolRuntimeService>(ServiceVisibility::Published)
            .ok()
            .flatten()
            .unwrap();
        let scope = authority.root_scope();

        // 真实的本地文件服务，工作目录就是会话的工作目录。
        let file_tools = ["read", "write", "edit"]
            .iter()
            .any(|tool| tools.contains(tool));
        if file_tools {
            root.spawn(
                PreparedPlugin::prepare(FileSystemPlugin, FileSystemConfig::new(&directory))
                    .unwrap(),
            )
            .await
            .unwrap();
        }
        let kia: Arc<dyn KiaFileInterceptor> = Arc::new(PassKia);
        let write = WriteOptions::new(directory.clone());
        if tools.contains(&"read") {
            mount_read(&root, scope.clone(), &directory, kia.clone()).await;
        }
        if tools.contains(&"write") {
            mount_write(&root, scope.clone(), write.clone(), kia.clone()).await;
        }
        if tools.contains(&"edit") {
            mount_edit(&root, scope.clone(), write, kia).await;
        }
        let shells: Vec<ShellKind> = [
            ("bash", ShellKind::Bash),
            ("powershell", ShellKind::PowerShell),
        ]
        .into_iter()
        .filter(|(tool, _)| tools.contains(tool))
        .map(|(_, kind)| kind)
        .collect();
        let native = if shells.is_empty() {
            None
        } else {
            Some(mount_shells(&root, scope.clone(), &directory, &shells).await)
        };

        // 真实的配置插件：“始终允许”写入的规则落在这里的配置文件里。
        let paths = super::settings::write_user_settings(&settings_root, r#"{"permissions":{}}"#);
        super::session::mount_at(&root, directory.clone()).await;
        root.spawn(PreparedPlugin::prepare(SettingsPlugin, Some(paths)).unwrap())
            .await
            .unwrap();

        let permission = PermissionConfig {
            tool_scope: Some(scope),
            default_working_directory: Some(directory.clone()),
            ..permission
        };
        root.spawn(PreparedPlugin::prepare(PermissionEvaluatePlugin, permission).unwrap())
            .await
            .unwrap();
        root.spawn(
            PreparedPlugin::prepare(PermissionApprovalPlugin, ApprovalConfig::default()).unwrap(),
        )
        .await
        .unwrap();
        Self {
            runtime,
            root,
            service,
            authority,
            workspace: directory,
            settings_root,
            _native: native,
            _environment: environment,
            _workspace: workspace,
            _settings: settings,
        }
    }

    fn call_context(&self) -> ToolCallContext {
        let caller = self
            .authority
            .caller(
                AgentId::from("agent".to_owned()),
                SessionId::from("s".to_owned()),
                Vec::new(),
            )
            .unwrap();
        let access =
            ToolAccessPolicy::new(caller, self.authority.root_scope(), None, BTreeSet::new())
                .unwrap();
        let mut request = CallContext::new(
            "request".into(),
            "trace".into(),
            Instant::now() + Duration::from_secs(60),
            "alice".into(),
        );
        request.session_id = Some(SessionId::from("s".to_owned()));
        request.workspace_id = Some("w".into());
        ToolCallContext::new(request, access).unwrap()
    }

    /// 模型发出的一次工具调用。
    pub fn call(&self, tool: &str, id: &str, arguments: Value) -> ToolCall {
        ToolCall {
            call_id: ToolCallId::from(id.to_owned()),
            name: tool_execution_contracts::ToolName::new(tool).unwrap(),
            arguments,
        }
    }

    /// 发起一次工具调用并立刻返回；调用停在需要用户回复的地方时，这个任务保持未完成。
    pub fn start(&self, call: ToolCall) -> JoinHandle<Arc<ToolInvocationResult>> {
        let service = self.service.clone();
        let context = self.call_context();
        tokio::spawn(async move {
            match service.prepare(call, context).await.unwrap() {
                ToolPreparation::Ready(prepared) => service.invoke(prepared).await.unwrap(),
                ToolPreparation::Finished(result) => result,
            }
        })
    }

    /// 发起并等待一次不需要用户回复的工具调用。
    pub async fn run(&self, call: ToolCall) -> Verdict {
        verdict(&self.start(call).await.unwrap())
    }

    /// 等待审批模块里出现待审批请求，返回第一条。
    pub async fn wait_pending(&self) -> PendingPermission {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let pending = self.list_pending().await;
                if let Some(first) = pending.permissions.first() {
                    return first.clone();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the call should create a pending approval request")
    }

    /// 审批模块里当前的待审批请求。
    pub async fn list_pending(&self) -> PendingPermissions {
        self.root
            .get::<PermissionApprovalService>()
            .unwrap()
            .call_async(|service, _| async move {
                service
                    .list_pending_permissions(ListPendingPermissionsQuery::default())
                    .await
            })
            .await
            .unwrap()
            .unwrap()
    }

    /// 用户回复审批请求。
    pub async fn reply(&self, request_id: &str, choice: ReplyChoice) {
        self.root
            .get::<PermissionApprovalService>()
            .unwrap()
            .call_async(|service, _| async move {
                service
                    .reply_permission(ReplyPermission {
                        request_id: request_id.to_owned(),
                        reply: Some(choice),
                        message: None,
                    })
                    .await
            })
            .await
            .unwrap()
            .unwrap();
    }

    /// 给调用方所在会话追加一个只对该会话生效的工作目录。
    pub async fn add_directory(&self, path: std::path::PathBuf) {
        self.root
            .get::<AdditionalDirectoriesService>()
            .unwrap()
            .call_async(move |manager, _| async move {
                manager
                    .add_additional_directory(AddAdditionalDirectory {
                        session_id: "s".to_owned(),
                        path,
                        persist: false,
                        directory: None,
                    })
                    .await
            })
            .await
            .unwrap()
            .unwrap();
    }

    /// 切换调用方所在会话的权限模式。
    pub async fn set_mode(&self, mode: &str) {
        super::permission_evaluate::set_mode(&self.root, mode).await
    }

    /// 读取调用方所在会话当前的权限模式。
    pub async fn mode(&self) -> String {
        self.root
            .get::<SessionPermissionModeService>()
            .unwrap()
            .call_async(|service, _| async move {
                service
                    .get_session_permission_mode(super::permission_evaluate::session())
                    .await
            })
            .await
            .unwrap()
            .unwrap()
            .binding
            .mode_id
    }

    /// 向会话的规则里加一条运行时规则（斜杠命令运行时添加的那一类）。
    pub async fn add_rule(&self, rule: RuleSpec) {
        let rules = self.root.get::<RuleManagementService>().unwrap();
        let revision = rules
            .call_async(|service, _| async move { service.get_permission_rules(scope()).await })
            .await
            .unwrap()
            .unwrap()
            .revision;
        rules
            .call_async(move |service, _| async move {
                service
                    .update_permission_rules(scope(), revision, vec![RuleChange::Add(rule)])
                    .await
            })
            .await
            .unwrap()
            .unwrap();
    }

    /// 一条按工具名匹配的会话规则。
    pub fn tool_rule(tool: &str, behavior: DecisionVote) -> RuleSpec {
        RuleSpec {
            id: format!("Session/{tool}"),
            matcher_id: "tool_name_equals".into(),
            behavior,
            parameters: json!({ "name": tool }),
            source: PermissionRuleSource::Session,
        }
    }
}

/// 把一次调用的结果整理成完成或拒绝；执行异常说明链路本身出了问题，直接报错。
pub fn verdict(result: &ToolInvocationResult) -> Verdict {
    match result.outcome() {
        Ok(ToolOutcome::Completed(output)) => Verdict::Completed(output.clone()),
        Ok(ToolOutcome::Denied { reason, .. }) => Verdict::Denied {
            reason: reason.clone(),
        },
        // 测试链路不产生 defer；仅保持枚举穷尽，避免把它误当成执行异常。
        Ok(ToolOutcome::Deferred { reason }) => Verdict::Denied {
            reason: reason.clone(),
        },
        Err(error) => panic!("tool call failed outside the permission chain: {error:?}"),
    }
}

/// 断言审批模块里没有待审批请求。
pub async fn assert_no_pending(chain: &Chain) {
    let pending = chain.list_pending().await;
    assert!(pending.permissions.is_empty(), "{pending:?}");
}
