//! 处理工具运行时的 tool.execute.ask：为一次被询问的工具调用创建审批请求、等待用户回复，
//! 并把审批结果映射回工具运行时的询问结果。
//! 插件装配监听 tool.execute.ask，把事件里的调用资料转换成这里使用的请求，再交给本处理器。
use crate::contracts::permission_approval::*;
use codeagent_plugin_permission::contracts::permission::{DecisionVote, EvaluationScope};
use codeagent_plugin_permission::permission_rules::parse_permission_rules::COMMAND_TOOLS;
use core_contracts::AgentIdentity;
use serde_json::{Value, json};
use std::{
    future::Future,
    hash::{Hash, Hasher},
    pin::Pin,
    sync::Arc,
};

/// 工具运行时发起询问时提供的、本处理器需要的资料。
#[derive(Clone, Debug)]
pub struct ToolExecuteAskRequest {
    /// 发起调用的主体。
    pub subject: String,
    /// 工作区标识。
    pub workspace: Option<String>,
    /// 会话标识。
    pub session: Option<String>,
    /// 发起请求的 Turn 标识。
    pub turn_id: Option<String>,
    /// 工具名。
    pub tool_name: String,
    /// 工具的输入参数。
    pub arguments: Value,
    /// 本次工具调用的标识。
    pub call_id: String,
    /// 需要询问的原因。
    pub reasons: Vec<String>,
    /// 发起请求的 Agent，子代理或团队成员发起时提供。
    pub agent: Option<ToolExecuteAskAgent>,
    /// 发起请求的代理身份；由工具运行时随询问带入（Agent Runtime 在准备调用时写入 `CallContext`）。
    pub identity: Option<AgentIdentity>,
    /// 发起请求时会话的工作目录；由处理器在接管询问前查询并填入。
    pub directory: Option<std::path::PathBuf>,
}

/// 发起询问的 Agent 信息。
#[derive(Clone, Debug, PartialEq)]
pub struct ToolExecuteAskAgent {
    /// Agent 标识，格式 `workerName@teamName`。
    pub id: String,
    /// Agent 显示名。
    pub name: String,
    /// Agent 显示颜色。
    pub color: String,
}

/// 回给工具运行时的询问结果。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ToolExecuteAskResolution {
    /// 用户同意，本次调用可以执行；附带用户在批准时补充的反馈。
    Allow {
        /// 用户批准时附带的反馈，没有则为空。
        feedback: Option<String>,
    },
    /// 用户拒绝。
    Rejected {
        /// 拒绝原因。
        reason: String,
    },
    /// 请求被取消或已过期，本次调用不能执行。
    Cancelled,
    /// 审批服务不可用，无法得到结果。
    Unavailable,
}

/// 同步的路由判断：接管这次询问，还是交给后面的处理方。
pub enum ToolExecuteAskRoute {
    /// 不接管，交给后面的处理方。
    Next,
    /// 接管这次询问；future 在工具运行时认领后才会执行。
    Handle(Pin<Box<dyn Future<Output = ToolExecuteAskResolution> + Send + 'static>>),
}

impl std::fmt::Debug for ToolExecuteAskRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Next => f.write_str("Next"),
            Self::Handle(_) => f.write_str("Handle"),
        }
    }
}

/// 工具运行时询问的处理方：把询问转成审批插件的权限请求。
pub struct HandleToolExecuteAsk {
    approval: Arc<dyn ManagePermissionApproval>,
    directories: Option<
        Arc<dyn codeagent_plugin_permission::permission_evaluate::config::ReadSessionDirectory>,
    >,
}
impl HandleToolExecuteAsk {
    /// 使用审批插件的业务接口创建处理器；目录读取器缺席时请求不记录目录。
    pub fn new(
        approval: Arc<dyn ManagePermissionApproval>,
        directories: Option<
            Arc<dyn codeagent_plugin_permission::permission_evaluate::config::ReadSessionDirectory>,
        >,
    ) -> Self {
        Self {
            approval,
            directories,
        }
    }

    /// 同步判断是否接管。路由阶段不产生任何交互；没有会话标识时无法确定审批范围，交给后面的处理方。
    pub fn route(&self, request: ToolExecuteAskRequest) -> ToolExecuteAskRoute {
        if !request
            .session
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            return ToolExecuteAskRoute::Next;
        }
        if request.subject.trim().is_empty() || request.call_id.trim().is_empty() {
            return ToolExecuteAskRoute::Next;
        }
        let approval = self.approval.clone();
        let directories = self.directories.clone();
        ToolExecuteAskRoute::Handle(Box::pin(async move {
            let mut request = request;
            resolve_directory(&mut request, directories.as_ref()).await;
            approval.handle_tool_execute_ask(request).await
        }))
    }
}

// 根据调用标识、工具名和参数计算绑定摘要，用于识别同一个操作的重复请求。
fn binding_digest(request: &ToolExecuteAskRequest) -> [u8; 32] {
    let mut digest = [0u8; 32];
    let mut text = String::new();
    text.push_str(&request.call_id);
    text.push('\u{0}');
    text.push_str(&request.tool_name);
    text.push('\u{0}');
    // 参数序列化失败时按空参数处理，不影响审批流程。
    text.push_str(&request.arguments.to_string());
    for (index, slot) in digest.iter_mut().enumerate() {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (index as u64).hash(&mut hasher);
        text.hash(&mut hasher);
        *slot = u8::try_from(hasher.finish() % 256).unwrap_or(0);
    }
    digest
}

/// 工具询问默认的“始终允许”计划：把这次调用的允许规则写入项目本地配置（localSettings）。
/// 写入失败时审批模块会把这次回复降级为“允许一次”。
// TODO(始终允许的规则内容)：命令类工具按命令文本生成规则，其他工具按工具名生成；
// 更精确的规则（例如按命令前缀）待确认后补充。
fn always_allow_plan(request: &ToolExecuteAskRequest) -> AlwaysAuthorizationPlan {
    let is_command_tool = COMMAND_TOOLS.contains(&request.tool_name.as_str());
    let matcher = if is_command_tool {
        (
            "command_content",
            json!({ "tool": request.tool_name, "pattern": request.arguments.get("command").cloned().unwrap_or(Value::Null) }),
        )
    } else {
        ("tool_name_equals", json!({ "name": request.tool_name }))
    };
    let raw = match &request.arguments.get("command") {
        Some(command) if is_command_tool => {
            format!(
                "{}({})",
                request.tool_name,
                command.as_str().unwrap_or_default()
            )
        }
        _ => request.tool_name.clone(),
    };
    let rule = codeagent_plugin_permission::contracts::permission_rules::RuleSpec {
        id: format!("LocalSettings/{raw}"),
        matcher_id: matcher.0.into(),
        behavior: DecisionVote::Allow,
        parameters: matcher.1,
        source: codeagent_plugin_permission::contracts::permission_rules::PermissionRuleSource::LocalSettings,
    };
    AlwaysAuthorizationPlan {
        handler_id: "settings_rule_grant".into(),
        plan_schema: "settings-rule-grant/v1".into(),
        parameters: json!({
            "scope": EvaluationScope {
                subject: request.subject.clone(),
                workspace: request.workspace.clone(),
                session: request.session.clone().unwrap_or_default(),
                run: None,
            },
            // 写入配置不依赖内存规则的版本，这里固定为 0。
            "expected_revision": 0,
            "rules": [rule],
            "source": "localSettings",
        }),
        authorization_summary: format!("始终允许执行工具 {}", request.tool_name),
    }
}

fn presentation(request: &ToolExecuteAskRequest) -> AskPresentation {
    let mut reasons = Vec::new();
    let _ = reasons.try_reserve(request.reasons.len());
    reasons.extend(request.reasons.iter().cloned());
    let rule_content = super::danger_marking::rule_content_of(&reasons).map(str::to_owned);
    let command = request
        .arguments
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or_default();
    // 危险标记只在创建时算一次，之后随记录持久化，列表和事件都读同一个结果。
    let is_danger = COMMAND_TOOLS.contains(&request.tool_name.as_str()).then(|| {
        super::danger_marking::is_dangerous_shell_ask(
            &request.tool_name,
            rule_content.as_deref(),
            command,
        )
    });
    AskPresentation {
        title: format!("确认执行工具 {}", request.tool_name),
        message: if reasons.is_empty() {
            "这次操作需要你的确认。".into()
        } else {
            reasons.join("；")
        },
        details: json!({
            "tool": request.tool_name,
            "arguments": request.arguments,
            "call_id": request.call_id,
            "tool_call": { "callID": request.call_id },
            "agent": request.agent.as_ref().map(|agent| {
                json!({ "id": agent.id, "name": agent.name, "color": agent.color })
            }),
            "reasons": reasons,
            "is_danger": is_danger,
        }),
    }
}

trait ResolveToolExecuteAsk: Send + Sync {
    async fn handle_tool_execute_ask(
        &self,
        request: ToolExecuteAskRequest,
    ) -> ToolExecuteAskResolution;
}
/// Only the invocation that created a pending request can withdraw it.
/// A listener may remain alive on the Cordis executor after the caller aborts.
struct PendingToolAsk(Option<Box<dyn FnOnce() + Send>>);

impl PendingToolAsk {
    fn new(owner: &Arc<dyn ManagePermissionApproval>, request_id: String) -> Self {
        use core_runtime_services::recovery::{ApprovalStatus, approval_bridge};
        let service = Arc::downgrade(owner);
        let runtime = tokio::runtime::Handle::try_current().ok();
        let cancel = move || {
            let (Some(runtime), Some(owner)) = (runtime, service.upgrade()) else {
                return;
            };
            runtime.spawn(async move {
                let result = owner.cancel_permission_ask(CancelAsk {
                    request_id,
                    command_id: "tool-withdrawn".into(),
                }).await;
                if !matches!(result, Ok(_) | Err(ApprovalError::AlreadyFinalized(_))) {
                    agent_telemetry::event!(Warn, "withdrawn tool approval could not be closed");
                    tracing::warn!(target: crate::LOG_TARGET, "withdrawn tool approval could not be closed");
                }
            });
        };
        match approval_bridge() {
            Some(bridge) if bridge.status() != ApprovalStatus::Initial => {
                bridge.on_withdrawal(cancel);
                Self(Some(Box::new(move || {
                    bridge.disarm();
                })))
            }
            _ => Self(Some(Box::new(cancel))),
        }
    }
}

impl Drop for PendingToolAsk {
    fn drop(&mut self) {
        if let Some(cancel) = self.0.take() {
            cancel();
        }
    }
}

impl ResolveToolExecuteAsk for Arc<dyn ManagePermissionApproval> {
    // 创建审批请求并等待用户回复，再把审批结果映射为工具运行时的询问结果。
    async fn handle_tool_execute_ask(
        &self,
        request: ToolExecuteAskRequest,
    ) -> ToolExecuteAskResolution {
        // 事件入口：记录这次询问由哪个会话的哪次工具调用触发。工具参数和展示内容不记录。
        let call_id = crate::diagnostic_id(&request.call_id);
        agent_telemetry::event!(
            Info,
            "approval_ask_triggered",
            optional_session_id = request.session.as_deref(),
            optional_turn_id = request.turn_id.as_deref(),
            call_id = &request.call_id,
        );
        tracing::info!(
            target: crate::LOG_TARGET,
            event = "tool.execute.ask",
            session_id = request.session.as_deref(),
            turn_id = request.turn_id.as_deref(),
            call_id,
            tool_name = crate::diagnostic_id(&request.tool_name),
            "approval_ask_triggered"
        );
        let scope = AskScope {
            subject: request.subject.clone(),
            workspace: request.workspace.clone(),
            session: request.session.clone(),
            directory: request.directory.clone(),
        };
        let create = CreateAskRequest {
            scope,
            // 同一次工具调用的重复询问使用同一个键，不会重复创建审批请求。
            idempotency_key: format!("tool.execute.ask:{}", request.call_id),
            correlation: AskCorrelation {
                category: "tool.execute".into(),
                operation_id: request.call_id.clone(),
                binding_digest: binding_digest(&request),
            },
            presentation: presentation(&request),
            timeout: None,
            always_plan: Some(always_allow_plan(&request)),
            identity: request.identity.clone(),
            extras: Default::default(),
        };
        let Ok(receipt) = self.create_permission_ask(create).await else {
            agent_telemetry::event!(
                Error,
                "approval_ask_unavailable",
                optional_session_id = request.session.as_deref(),
                call_id = &request.call_id,
            );
            tracing::error!(
                target: crate::LOG_TARGET,
                session_id = request.session.as_deref(), call_id,
                "error.type" = "create_failed",
                "approval_ask_unavailable"
            );
            return ToolExecuteAskResolution::Unavailable;
        };
        let request_id = receipt.request.id;
        let mut pending = if receipt.created {
            PendingToolAsk::new(self, request_id.clone())
        } else {
            PendingToolAsk(None)
        };
        let Ok(view) = self.wait_permission_approval(request_id.clone()).await else {
            agent_telemetry::event!(
                Error,
                "approval_ask_unavailable",
                optional_session_id = request.session.as_deref(),
                call_id = &request.call_id,
                approval_id = &request_id,
            );
            tracing::error!(
                target: crate::LOG_TARGET,
                session_id = request.session.as_deref(), call_id,
                request_id = %request_id,
                "error.type" = "wait_failed",
                "approval_ask_unavailable"
            );
            return ToolExecuteAskResolution::Unavailable;
        };
        pending.0 = None;
        match view.state {
            AskState::Approved => ToolExecuteAskResolution::Allow {
                feedback: view
                    .reply_message
                    .map(|text| text.trim().to_owned())
                    .filter(|text| !text.is_empty()),
            },
            AskState::Rejected => ToolExecuteAskResolution::Rejected {
                reason: view
                    .reply_message
                    .as_deref()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .unwrap_or("用户拒绝了这次操作")
                    .to_owned(),
            },
            AskState::Cancelled | AskState::Expired => ToolExecuteAskResolution::Cancelled,
            AskState::Pending => ToolExecuteAskResolution::Unavailable,
        }
    }
}

/// 把工具运行时的询问事件转成处理器使用的请求。
///
/// 身份由工具运行时随询问带来：Agent Runtime 在准备调用时写入，工具运行时原样保留。
pub(crate) fn tool_request(
    request: &tool_execution_contracts::services::tool_runtime::ToolAskRequest,
) -> ToolExecuteAskRequest {
    let input = request.input();
    let execution = input.execution();
    let call = execution.call();
    let origin = execution.origin();
    ToolExecuteAskRequest {
        subject: origin.subject_id().to_string(),
        workspace: origin.workspace_id().map(|id| id.to_string()),
        session: Some(execution.caller().session_id().to_string()),
        turn_id: origin.turn_id().map(|id| id.as_str().to_string()),
        tool_name: call.name.as_str().to_owned(),
        // 审批与 TUI 展示使用 rewrite waterfall 之后的有效入参。
        arguments: execution.effective_arguments().clone(),
        call_id: call.call_id.as_str().to_owned(),
        reasons: input.reasons().to_vec(),
        agent: None,
        identity: execution.origin().identity().cloned(),
        directory: None,
    }
}

/// 接管询问前解析会话的工作目录；没有会话或读取器缺席时保持为空。
pub(crate) async fn resolve_directory(
    request: &mut ToolExecuteAskRequest,
    directories: Option<
        &Arc<dyn codeagent_plugin_permission::permission_evaluate::config::ReadSessionDirectory>,
    >,
) {
    let Some(reader) = directories else {
        return;
    };
    let Some(session) = request.session.as_deref() else {
        return;
    };
    request.directory = reader.read_session_directory(session).await.ok().flatten();
    // 会话目录按存储时的统一写法记录，列表过滤时才能与客户端传来的目录比较。
    request.directory = request
        .directory
        .take()
        .map(|directory| {
            codeagent_plugin_permission::permission_evaluate::check_path_in_working_directory::normalize_path(
                &directory,
            )
        });
}

/// 把处理器的结论转成工具运行时的询问结论。
fn resolution(result: ToolExecuteAskResolution) -> tool_execution_contracts::AskResolution {
    match result {
        ToolExecuteAskResolution::Allow { .. } => tool_execution_contracts::AskResolution::Allow,
        ToolExecuteAskResolution::Rejected { reason } => {
            tool_execution_contracts::AskResolution::Rejected { reason }
        }
        ToolExecuteAskResolution::Cancelled => tool_execution_contracts::AskResolution::Cancelled,
        ToolExecuteAskResolution::Unavailable => {
            tool_execution_contracts::AskResolution::Unavailable
        }
    }
}

/// 把工具运行时的询问事件转成处理器使用的请求，并等待用户回复。
/// 返回 None 表示处理器不接管这次询问，调用方应当让事件继续传给后面的监听。
pub fn handle_tool_ask(
    handler: &HandleToolExecuteAsk,
    request: &tool_execution_contracts::services::tool_runtime::ToolAskRequest,
) -> Pin<Box<dyn Future<Output = Option<tool_execution_contracts::AskResolution>> + Send>> {
    let handled = handle_tool_ask_with_feedback(handler, request);
    Box::pin(async move { handled.await.map(|(resolution, _)| resolution) })
}

/// 与 [handle_tool_ask] 相同，但同时返回用户批准时附带的反馈。
pub fn handle_tool_ask_with_feedback(
    handler: &HandleToolExecuteAsk,
    request: &tool_execution_contracts::services::tool_runtime::ToolAskRequest,
) -> Pin<
    Box<
        dyn Future<Output = Option<(tool_execution_contracts::AskResolution, Option<String>)>>
            + Send,
    >,
> {
    match handler.route(tool_request(request)) {
        ToolExecuteAskRoute::Handle(future) => Box::pin(async move {
            let result = future.await;
            let feedback = match &result {
                ToolExecuteAskResolution::Allow { feedback } => feedback.clone(),
                _ => None,
            };
            Some((resolution(result), feedback))
        }),
        ToolExecuteAskRoute::Next => Box::pin(async { None }),
    }
}
