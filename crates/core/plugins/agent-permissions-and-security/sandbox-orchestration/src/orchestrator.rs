//! 一次命令的完整流程。
//!
//! 编排层只负责按顺序调用各个规则模块和适配层，自身不含任何判断。

use crate::{
    admission::{AdmissionInput, AdmissionRules, AdmissionVerdict},
    command::{self, CommandLimits, Launch},
    decision::{self, Decision},
    restrictions::{RestrictionComposer, RestrictionContext},
    settings::SandboxSettings,
    state::SettingsCache,
};
use permission_contracts::directory_scope::{DirectoryScopeError, SessionDirectoryScope};
use sandbox_execution_contracts::{
    CommandTool, SandboxAssessment, SandboxDecision, SandboxProcess, SandboxRunRequest,
    SandboxStartError, SandboxUnavailable,
};
use std::{future::Future, pin::Pin, sync::Arc};

/// 命令工具在创建进程之前交来的一条命令。
#[derive(Debug)]
pub struct Call {
    /// 发起命令的会话。
    pub session_id: String,
    /// 发起命令的命令工具。
    pub tool: CommandTool,
    /// 命令工具收到的命令文本；取不出来时为 `None`。
    pub command: Option<String>,
    /// 命令工具准备好的启动内容。
    pub launch: Launch,
    /// 调用是否已被取消。
    pub cancelled: bool,
    /// 命令工具的取消信号，传给沙箱里的命令。
    pub cancellation: core_contracts::CancellationToken,
}

/// 编排层对一条命令的处理结果。
pub enum Handling {
    /// 不进沙箱，由命令工具在本地启动。
    Host,
    /// 不执行这条命令，并把原因作为它的最终结果。
    Refuse { reason: String },
    /// 在沙箱里启动了命令，这是它的进程。
    Confine { process: Arc<dyn SandboxProcess> },
}

/// 编排过程中无法继续的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrchestrationError {
    /// 取不到会话的目录范围。
    Scope(String),
    /// 取不到沙箱配置。
    Settings(String),
    /// 命令无法交给沙箱。
    InvalidCommand(String),
}

impl std::fmt::Display for OrchestrationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OrchestrationError::Scope(detail) => write!(f, "the session directories are unavailable: {detail}"),
            OrchestrationError::Settings(detail) => write!(f, "the sandbox settings are unavailable: {detail}"),
            OrchestrationError::InvalidCommand(detail) => write!(f, "the command cannot run in a sandbox: {detail}"),
        }
    }
}

/// 读取一次命令需要的会话信息。
pub trait DirectoryScopeSource: Send + Sync {
    fn scope<'a>(
        &'a self,
        session_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<SessionDirectoryScope, DirectoryScopeError>> + Send + 'a>>;
}

/// 调用执行插件。
pub trait RuntimeSource: Send + Sync {
    fn assess<'a>(
        &'a self,
        request: Arc<SandboxRunRequest>,
    ) -> Pin<Box<dyn Future<Output = Result<SandboxAssessment, SandboxUnavailable>> + Send + 'a>>;

    fn run<'a>(
        &'a self,
        request: Arc<SandboxRunRequest>,
        decision: SandboxDecision,
    ) -> Pin<
        Box<dyn Future<Output = Result<Arc<dyn SandboxProcess>, SandboxStartError>> + Send + 'a>,
    >;
}

pub struct Orchestrator {
    settings: Arc<SettingsCache>,
    scope: Arc<dyn DirectoryScopeSource>,
    runtime: Arc<dyn RuntimeSource>,
    admission: AdmissionRules,
    composer: RestrictionComposer,
    limits: CommandLimits,
}

impl Orchestrator {
    pub fn new(
        settings: Arc<SettingsCache>,
        scope: Arc<dyn DirectoryScopeSource>,
        runtime: Arc<dyn RuntimeSource>,
        limits: CommandLimits,
    ) -> Self {
        Self {
            settings,
            scope,
            runtime,
            admission: AdmissionRules::new(),
            composer: RestrictionComposer::new(),
            limits,
        }
    }

    /// 处理一条命令。
    pub async fn handle(&self, call: Call) -> Result<Handling, OrchestrationError> {
        // 1. 会话的目录范围，其中有会话的工作目录。
        let scope = self
            .scope
            .scope(&call.session_id)
            .await
            .map_err(|error| OrchestrationError::Scope(error.to_string()))?;
        // 2. 这个工作目录对应的沙箱配置。
        let settings = self
            .settings
            .get(&scope.working_directory)
            .await
            .map_err(OrchestrationError::Settings)?;
        // 3. 是否进沙箱。
        let no_command = String::new();
        let verdict = self.admission.evaluate(&AdmissionInput {
            cancelled: call.cancelled,
            settings: &settings,
            platform_supported: crate::admission::Platform::current_supported(),
            command: call.command.as_ref().unwrap_or(&no_command),
        });
        match verdict {
            AdmissionVerdict::Cancelled | AdmissionVerdict::Host(_) => Ok(Handling::Host),
            AdmissionVerdict::Unavailable => Ok(match decision::when_unavailable(
                &settings,
                &SandboxUnavailable::UnsupportedSystem,
            ) {
                Decision::Refuse { reason } => Handling::Refuse { reason },
                Decision::Host => Handling::Host,
                Decision::Run(_) => unreachable!("an unavailable sandbox never leads to a run"),
            }),
            AdmissionVerdict::Sandboxed => self.run_sandboxed(&call, &settings, &scope).await,
        }
    }

    async fn run_sandboxed(
        &self,
        call: &Call,
        settings: &SandboxSettings,
        scope: &SessionDirectoryScope,
    ) -> Result<Handling, OrchestrationError> {
        // 4. 命令和限制。
        let restrictions = self
            .composer
            .compose(&RestrictionContext { scope, settings });
        let tool = call.tool;
        let audit_log_directory = settings
            .audit_log
            .then(|| settings.audit_log_directory.clone())
            .flatten();
        let request = Arc::new(
            command::prepare(
                call.launch.clone(),
                tool,
                restrictions,
                audit_log_directory,
                call.cancellation.clone(),
                &self.limits,
            )
            .map_err(|error| OrchestrationError::InvalidCommand(error.to_string()))?,
        );
        // 5. 执行插件报告事实；没有可用的沙箱时按配置处理。
        let assessment = match self.runtime.assess(Arc::clone(&request)).await {
            Ok(assessment) => assessment,
            Err(SandboxUnavailable::InvalidRequest(detail)) => {
                return Err(OrchestrationError::InvalidCommand(detail));
            }
            // Bash 只能在提权模式里启动，交给非提权模式只会失败。
            Err(SandboxUnavailable::ModeUnavailable(_)) if call.tool == CommandTool::Bash => {
                return Ok(match decision::when_mode_unavailable() {
                    Decision::Host => Handling::Host,
                    other => unreachable!(
                        "a Bash command without the elevated mode always runs outside the sandbox: {other:?}"
                    ),
                });
            }
            Err(reason) => {
                return Ok(match decision::when_unavailable(settings, &reason) {
                    Decision::Refuse { reason } => Handling::Refuse { reason },
                    Decision::Host => Handling::Host,
                    Decision::Run(_) => unreachable!("an unavailable sandbox never leads to a run"),
                });
            }
        };
        // 6. 业务插件做出决定。
        let decision = match decision::when_assessed(settings, &assessment) {
            Decision::Run(decision) => decision,
            // `when_assessed` always runs.
            _ => unreachable!("an assessment always leads to a run"),
        };
        // 7. 启动。等待和终止由命令工具按它的需要调用。
        let process = match self.runtime.run(Arc::clone(&request), decision).await {
            Ok(process) => process,
            Err(SandboxStartError::ModeUnavailable(_)) if call.tool == CommandTool::Bash => {
                return Ok(match decision::when_mode_unavailable() {
                    Decision::Host => Handling::Host,
                    other => unreachable!(
                        "a Bash command without the elevated mode always runs outside the sandbox: {other:?}"
                    ),
                });
            }
            Err(error) => {
                return Ok(Handling::Refuse {
                    reason: format!("the sandbox did not start the command: {error}"),
                });
            }
        };
        Ok(Handling::Confine { process })
    }
}
