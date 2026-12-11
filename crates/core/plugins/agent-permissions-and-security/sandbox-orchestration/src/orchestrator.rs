//! 一次调用的完整流程。
//!
//! 编排层只负责按顺序调用各个规则模块和适配层，自身不含任何判断。

use crate::{
    admission::{AdmissionInput, AdmissionRules, AdmissionVerdict},
    command::{self, CommandError, CommandLimits},
    decision::{self, Decision},
    outcome::{self, ExecutionSummary},
    restrictions::{RestrictionComposer, RestrictionContext},
    settings::SandboxSettings,
    state::SettingsCache,
};
use core_contracts::CancellationToken;
use permission_contracts::directory_scope::{DirectoryScopeError, SessionDirectoryScope};
use sandbox_execution_contracts::{
    SandboxAssessment, SandboxDecision, SandboxProcess, SandboxRunRequest, SandboxStartError,
    SandboxUnavailable,
};
use shell_contracts::ShellKind;
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

/// 一次命令工具的调用，已经从工具事件里取出。
#[derive(Debug)]
pub struct Call {
    pub session_id: String,
    pub kind: ShellKind,
    pub command: String,
    pub timeout: Option<Duration>,
    pub cancelled: bool,
    pub cancellation: CancellationToken,
    /// 请求在后台运行。沙箱没有后台运行方式。
    pub background: bool,
    /// 让工具运行时的取消信号传到沙箱请求的后台任务。
    pub _watcher: crate::plugin::interceptor::CallWatcher,
}

/// 编排层对一次调用的处理结果。
#[derive(Debug, PartialEq, Eq)]
pub enum Handling {
    /// 不进沙箱，由命令工具自己执行。
    Host,
    /// 在沙箱里执行完毕，这是要返回给工具的结果和执行说明。
    Produced {
        output: shell_contracts::ShellToolOutput,
        summary: serde_json::Value,
    },
    /// 拒绝执行，原因返回给调用方。
    Refused {
        reason: String,
        code: &'static str,
    },
}

/// 编排过程中无法继续的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrchestrationError {
    /// 所需的解释器没有安装，与命令工具遇到同样情况时的结论一致。
    InterpreterMissing(ShellKind),
    /// 命令没有启动，原因是沙箱正忙或启动失败。
    NotStarted(String),
    /// 命令启动后执行插件报告了错误。
    Execution(String),
    /// 沙箱配置或会话目录无法取得。
    Unavailable(String),
}

/// 取得会话目录范围的入口。
pub trait DirectoryScopeSource: Send + Sync {
    /// 会话的当前目录范围。
    fn scope<'a>(
        &'a self,
        session_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<SessionDirectoryScope, DirectoryScopeError>> + Send + 'a>>;
}

/// 调用沙箱执行插件的入口。
pub trait RuntimeSource: Send + Sync {
    /// 执行插件对这次请求的评估。
    fn assess<'a>(
        &'a self,
        request: Arc<SandboxRunRequest>,
    ) -> Pin<Box<dyn Future<Output = Result<SandboxAssessment, SandboxUnavailable>> + Send + 'a>>;
    /// 启动命令。错误表示命令没有启动。
    fn run<'a>(
        &'a self,
        request: Arc<SandboxRunRequest>,
        decision: SandboxDecision,
    ) -> Pin<
        Box<dyn Future<Output = Result<Box<dyn SandboxProcess>, SandboxStartError>> + Send + 'a>,
    >;
}

/// 一次调用的流程。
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

    /// 处理一次调用。
    pub async fn handle(&self, call: Call) -> Result<Handling, OrchestrationError> {
        // 1. 会话的目录范围，其中有会话的工作目录。
        let scope = self
            .scope
            .scope(&call.session_id)
            .await
            .map_err(|error| OrchestrationError::Unavailable(error.to_string()))?;
        // 2. 这个工作目录对应的沙箱配置。
        let settings = self
            .settings
            .get(&scope.working_directory)
            .await
            .map_err(OrchestrationError::Unavailable)?;
        // 3. 是否进沙箱。
        let verdict = self.admission.evaluate(&AdmissionInput {
            cancelled: call.cancelled,
            settings: &settings,
            platform_supported: crate::admission::Platform::current_supported(),
            command: &call.command,
        });
        match verdict {
            AdmissionVerdict::Cancelled | AdmissionVerdict::Host(_) => Ok(Handling::Host),
            AdmissionVerdict::Unavailable => Ok(match decision::when_unavailable(
                &settings,
                &SandboxUnavailable::UnsupportedSystem,
            ) {
                Decision::Refuse { reason } => Handling::Refused {
                    reason,
                    code: "sandbox_unavailable",
                },                // 只有 `Refuse` 和 `Host` 两种可能。
                _ => Handling::Host,
            }),
            AdmissionVerdict::Sandboxed => self.run_sandboxed(call, &settings, &scope).await,
        }
    }

    async fn run_sandboxed(
        &self,
        call: Call,
        settings: &SandboxSettings,
        scope: &SessionDirectoryScope,
    ) -> Result<Handling, OrchestrationError> {
        // 沙箱只有前台运行方式。不进沙箱的后台命令等于绕过沙箱，所以只在
        // 这条命令本来要进沙箱时拒绝它。
        if call.background {
            return Ok(Handling::Refused {
                reason: "background commands cannot run in the sandbox; run the command in the foreground or exclude it from the sandbox".into(),
                code: "sandbox_background_unsupported",
            });
        }
        // 4. 命令和限制。
        let restrictions = self
            .composer
            .compose(&RestrictionContext { scope, settings });
        let audit_log_directory = settings
            .audit_log
            .then(|| settings.audit_log_directory.clone())
            .flatten();
        let request = Arc::new(
            command::prepare(
                call.kind,
                &call.command,
                scope.working_directory.clone(),
                call.timeout,
                &self.limits,
                restrictions,
                audit_log_directory,
                call.cancellation.clone(),
            )
            .map_err(|error| match error {
                CommandError::InterpreterMissing(kind) => {
                    OrchestrationError::InterpreterMissing(kind)
                }
                CommandError::Invalid(detail) => OrchestrationError::NotStarted(detail),
            })?,
        );
        // 5. 执行插件报告事实；没有可用的沙箱时按配置处理。
        let assessment = match self.runtime.assess(Arc::clone(&request)).await {
            Ok(assessment) => assessment,
            Err(SandboxUnavailable::InvalidRequest(detail)) => {
                return Err(OrchestrationError::NotStarted(detail));
            }
            Err(reason) => {
                return Ok(match decision::when_unavailable(settings, &reason) {
                    Decision::Refuse { reason } => Handling::Refused {
                        reason,
                        code: "sandbox_unavailable",
                    },                    // 只有 `Refuse` 和 `Host` 两种可能。
                _ => Handling::Host,
                });
            }
        };
        // 6. 业务插件做出决定。
        let decision = match decision::when_assessed(settings, &assessment) {
            Decision::Run(decision) => decision,
            // `when_assessed` always runs.
            _ => unreachable!("an assessment always leads to a run"),
        };
        // 7. 启动并等待。
        let started = self
            .runtime
            .run(Arc::clone(&request), decision)
            .await
            .map_err(|error| OrchestrationError::NotStarted(error.to_string()))?;
        let outcome = started
            .wait()
            .await
            .map_err(|error| OrchestrationError::Execution(error.to_string()))?;
        let command_name = (call.kind == ShellKind::Bash)
            .then(|| command_name(&call.command))
            .flatten();
        Ok(Handling::Produced {
            output: outcome::tool_output(&outcome, command_name),
            summary: outcome::execution_summary(ExecutionSummary::sandboxed(
                &assessment,
                &outcome,
            )),
        })
    }
}

/// 命令名只用于展示退出码的含义，不参与任何判断。
fn command_name(command: &str) -> Option<String> {
    let program = command.split_whitespace().find(|word| !word.contains('='))?;
    let name = program.rsplit(['/', '\\']).next()?;
    Some(name.strip_suffix(".exe").unwrap_or(name).to_ascii_lowercase())
}