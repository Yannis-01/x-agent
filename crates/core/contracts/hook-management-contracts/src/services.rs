//! Typed Cordis services and event contracts for declarative hooks.
use crate::{CodeAgentHooks, ExecuteCodeAgentHookRequest, HookBatchResult};
use cordis_plugin_sdk::{Event, Service};
use std::sync::Arc;
pub struct CodeAgentHooksService(pub Arc<dyn CodeAgentHooks>);
impl Service for CodeAgentHooksService {
    const NAME: &'static str = "codeagent.hooks";
}
pub struct HookNotificationsService(pub Arc<dyn crate::HookNotifications>);
impl Service for HookNotificationsService {
    const NAME: &'static str = "codeagent.hooks.notifications";
}
pub struct ExecuteCodeAgentHook;
impl Event for ExecuteCodeAgentHook {
    const NAME: &'static str = "codeagent_execute_hook";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}
/// Refresh the settings snapshot owned by the Hooks plugin.
pub struct SessionReload;
impl Event for SessionReload {
    const NAME: &'static str = "session/reload";
    type Args = String;
    type Output = ();
}

pub struct PreToolUseHook;
impl Event for PreToolUseHook {
    const NAME: &'static str = "PreToolUse";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}
pub struct PostToolUseHook;
impl Event for PostToolUseHook {
    const NAME: &'static str = "PostToolUse";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}
pub struct PostToolUseFailureHook;
impl Event for PostToolUseFailureHook {
    const NAME: &'static str = "PostToolUseFailure";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct UserPromptSubmitHook;
impl Event for UserPromptSubmitHook {
    const NAME: &'static str = "UserPromptSubmit";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct StopHook;
impl Event for StopHook {
    const NAME: &'static str = "Stop";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct StopFailureHook;
impl Event for StopFailureHook {
    const NAME: &'static str = "StopFailure";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct SubagentStartHook;

/// `session.hook_execution` 纯通知载荷：单条 hook 执行的审计事实。
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct HookExecutionPayload {
    /// 会话 ID；无会话上下文时缺省。
    pub session_id: Option<String>,
    /// hook 条目 ID。
    pub hook_id: String,
    /// hook 配置名。
    pub hook_name: String,
    /// 声明式事件名（PreToolUse 等）。
    pub hook_event: String,
    /// 处理器类型（command/http/callback/prompt/agent/mcp_tool）。
    pub event_type: String,
    /// 归并后的单条结果 JSON。
    pub output: Option<String>,
    /// 原始 stdout。
    pub stdout: Option<String>,
    /// 原始 stderr。
    pub stderr: Option<String>,
    /// 进程退出码。
    pub exit_code: Option<i32>,
    /// 执行结局（ok/error）。
    pub outcome: Option<String>,
}

/// `session.hook_execution`：hook 触发执行时的纯通知事件（EventEnvelope 包裹）。
///
/// 事件名就是对外 SSE 事件名（wire 名 = 账本名），读侧直通；载荷保持领域形状
/// （snake_case），wire 形状由 sdk-integration 的读侧翻译条目生成。
pub struct HookExecutionEvent;

impl cordis_plugin_sdk::Event for HookExecutionEvent {
    const NAME: &'static str = "session.hook_execution";
    type Args = core_domain_events::EventEnvelope<HookExecutionPayload>;
    type Output = ();
}

/// `session.hook_output` 纯通知载荷：一次触发归并后的输出事实。
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct HookOutputPayload {
    /// 会话 ID；无会话上下文时缺省。
    pub session_id: Option<String>,
    /// 来源（声明式事件名）。
    pub source: String,
    /// 归并批次结果 JSON。
    pub output: Option<String>,
    /// 本次触发是否成功。
    pub succeeded: bool,
    /// command 型处理器的命令（如适用）。
    pub command: Option<String>,
    /// 是否产生阻断。
    pub blocked: Option<bool>,
}

/// `session.hook_output`：触发归并完成后的纯通知事件（EventEnvelope 包裹）。
///
/// 事件名就是对外 SSE 事件名（wire 名 = 账本名），读侧直通；载荷保持领域形状
/// （snake_case），wire 形状由 sdk-integration 的读侧翻译条目生成。
pub struct HookOutputEvent;

impl cordis_plugin_sdk::Event for HookOutputEvent {
    const NAME: &'static str = "session.hook_output";
    type Args = core_domain_events::EventEnvelope<HookOutputPayload>;
    type Output = ();
}
impl Event for SubagentStartHook {
    const NAME: &'static str = "SubagentStart";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct SubagentStopHook;
impl Event for SubagentStopHook {
    const NAME: &'static str = "SubagentStop";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct TaskCreatedHook;
impl Event for TaskCreatedHook {
    const NAME: &'static str = "TaskCreated";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct TaskCompletedHook;
impl Event for TaskCompletedHook {
    const NAME: &'static str = "TaskCompleted";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct TeammateIdleHook;
impl Event for TeammateIdleHook {
    const NAME: &'static str = "TeammateIdle";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct SessionStartHook;
impl Event for SessionStartHook {
    const NAME: &'static str = "SessionStart";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct SessionEndHook;
impl Event for SessionEndHook {
    const NAME: &'static str = "SessionEnd";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct PreCompactHook;
impl Event for PreCompactHook {
    const NAME: &'static str = "PreCompact";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct PostCompactHook;
impl Event for PostCompactHook {
    const NAME: &'static str = "PostCompact";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct NotificationHook;
impl Event for NotificationHook {
    const NAME: &'static str = "Notification";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct PermissionRequestHook;
impl Event for PermissionRequestHook {
    const NAME: &'static str = "PermissionRequest";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct PermissionDeniedHook;
impl Event for PermissionDeniedHook {
    const NAME: &'static str = "PermissionDenied";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct SetupHook;
impl Event for SetupHook {
    const NAME: &'static str = "Setup";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct InstructionsLoadedHook;
impl Event for InstructionsLoadedHook {
    const NAME: &'static str = "InstructionsLoaded";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct CwdChangedHook;
impl Event for CwdChangedHook {
    const NAME: &'static str = "CwdChanged";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct FileChangedHook;
impl Event for FileChangedHook {
    const NAME: &'static str = "FileChanged";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct WorktreeCreateHook;
impl Event for WorktreeCreateHook {
    const NAME: &'static str = "WorktreeCreate";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct WorktreeRemoveHook;
impl Event for WorktreeRemoveHook {
    const NAME: &'static str = "WorktreeRemove";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct ElicitationHook;
impl Event for ElicitationHook {
    const NAME: &'static str = "Elicitation";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct ElicitationResultHook;
impl Event for ElicitationResultHook {
    const NAME: &'static str = "ElicitationResult";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct ConfigChangeHook;
impl Event for ConfigChangeHook {
    const NAME: &'static str = "ConfigChange";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}

pub struct MessageDisplayHook;
impl Event for MessageDisplayHook {
    const NAME: &'static str = "MessageDisplay";
    type Args = ExecuteCodeAgentHookRequest;
    type Output = HookBatchResult;
}
