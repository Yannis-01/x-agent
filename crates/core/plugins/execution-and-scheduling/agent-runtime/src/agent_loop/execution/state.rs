//! 执行进度、预算快照与审批检查点。

use super::{KernelContext, KernelOutcome, KernelRunError, KernelTurnInput};
use crate::codeagent_plugin_agent_runtime::agent_loop::{
    Budget, KernelLimits, KernelMessage, KernelUsage, TextToolCall, TurnMachine,
    execution_limits::check_active,
};
use core_contracts::{
    ApprovalId, CallContext, CancellationToken, ErrorCategory, PluginId, PluginVersion, SessionId,
    SubjectId, TurnId, WorkspaceId,
};
use std::{collections::HashSet, fmt, time::Instant};

mod checkpoint_codec;
mod checkpoint_time;

pub use checkpoint_codec::{CheckpointError, CheckpointSealKey, WaitingCheckpointBinding};
pub(super) use checkpoint_time::CheckpointTime;

/// 等待审批时移交给应用层的检查点。
pub struct TurnCheckpoint(pub(super) Box<CheckpointData>);

impl TurnCheckpoint {
    /// 返回封存的待审批标识，供应用核对审批记录和决定请求。
    pub fn approval_id(&self) -> &ApprovalId {
        &self.0.approval_id
    }

    /// 获取签名覆盖的待审批调用。宿主据此重新计算当前门禁的绑定。
    pub fn pending_tool_call(&self) -> &TextToolCall {
        &self.0.call
    }

    pub fn approval_binding(&self) -> Option<[u8; 32]> {
        self.0.approval_binding
    }

    /// 将审批可见的时限限制在原 Turn 时限内。
    pub fn approval_expiry_limit(&self) -> Option<u64> {
        self.0.timing.map(|timing| timing.expiry_seconds())
    }

    /// 宿主在封存前绑定授权范围和实际模型配置。
    pub fn bind_approval(&mut self, binding: [u8; 32]) {
        self.0.approval_binding = Some(binding);
    }

    /// 等待审批时也允许应用层提交已经发生的模型用量。
    pub fn usage(&self) -> KernelUsage {
        self.0.progress.usage
    }
}

impl fmt::Debug for TurnCheckpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 调试信息仅保留标识和耗用量，避免输出模型消息与工具文本。
        formatter
            .debug_struct("TurnCheckpoint")
            .field("turn_id", &self.0.owner.turn_id)
            .field("usage", &self.0.progress.usage)
            .finish_non_exhaustive()
    }
}

pub(super) struct CheckpointData {
    pub(super) owner: Owner,
    pub(super) budget: Budget,
    pub(super) limits: KernelLimits,
    pub(super) deadline: Instant,
    pub(super) timing: Option<CheckpointTime>,
    pub(super) pause_version: i64,
    pub(super) restored: bool,
    pub(super) progress: Progress,
    pub(super) call: TextToolCall,
    pub(super) approval_id: ApprovalId,
    pub(super) approval_binding: Option<[u8; 32]>,
}

#[derive(Eq, PartialEq)]
pub(super) struct Owner {
    turn_id: TurnId,
    session_id: Option<SessionId>,
    workspace_id: Option<WorkspaceId>,
    subject_id: SubjectId,
    plugin_id: Option<PluginId>,
    plugin_version: Option<PluginVersion>,
}

impl Owner {
    pub(super) fn new(turn: &TurnMachine, context: &CallContext) -> Self {
        Self {
            turn_id: turn.turn_id.clone(),
            session_id: context.session_id.clone(),
            workspace_id: context.workspace_id.clone(),
            subject_id: context.subject_id.clone(),
            plugin_id: context.plugin_id.clone(),
            plugin_version: context.plugin_version.clone(),
        }
    }
}

#[derive(Default)]
pub(super) struct Progress {
    pub(super) messages: Vec<KernelMessage>,
    call_ids: HashSet<String>,
    context_bytes: usize,
    initial_messages: usize,
    pub(super) usage: KernelUsage,
}

impl Progress {
    pub(super) fn from_input(
        input: KernelTurnInput,
        max_context_bytes: usize,
    ) -> Result<Self, ErrorCategory> {
        let mut progress = Self::default();
        let mut has_input = false;
        for message in input.messages {
            has_input |= matches!(&message, KernelMessage::User(text) if !text.trim().is_empty());
            progress.push_message(message, max_context_bytes)?;
        }
        if !has_input {
            return Err(ErrorCategory::Validation);
        }
        progress.initial_messages = progress.messages.len();
        Ok(progress)
    }

    fn push_message(&mut self, message: KernelMessage, limit: usize) -> Result<(), ErrorCategory> {
        let bytes = self
            .context_bytes
            .checked_add(message.text_size())
            .filter(|&total| total <= limit)
            .ok_or(ErrorCategory::ResourceExhausted)?;
        if let KernelMessage::ToolCall(call) = &message {
            if call.call_id.trim().is_empty() || call.call_id.chars().any(char::is_control) {
                return Err(ErrorCategory::Validation);
            }
            if !self.call_ids.insert(call.call_id.clone()) {
                return Err(ErrorCategory::Conflict);
            }
        }
        self.context_bytes = bytes;
        self.messages.push(message);
        Ok(())
    }
}

pub(super) struct Execution<'a> {
    pub(super) turn: &'a mut TurnMachine,
    pub(super) context: &'a KernelContext,
    pub(super) cancellation: CancellationToken,
    pub(super) deadline: Instant,
    pub(super) timing: Option<CheckpointTime>,
    pub(super) progress: Progress,
}

impl Execution<'_> {
    fn check_active(&self) -> Result<(), KernelRunError> {
        check_active(&self.cancellation, &self.context.call, self.deadline)
            .map_err(|category| self.error(category))
    }

    pub(super) fn check_model_capacity(&self) -> Result<(), KernelRunError> {
        self.check_active()?;
        if self.turn.budget.used_steps >= self.turn.budget.max_steps
            || self.progress.usage.remaining_tokens(self.context.limits) == 0
        {
            return Err(self.error(ErrorCategory::ResourceExhausted));
        }
        Ok(())
    }

    pub(super) fn push_message(&mut self, message: KernelMessage) -> Result<(), KernelRunError> {
        self.progress
            .push_message(message, self.context.limits.max_context_bytes)
            .map_err(|category| self.error(category))
    }

    pub(super) fn error(&self, category: ErrorCategory) -> KernelRunError {
        KernelRunError {
            category,
            usage: self.progress.usage,
        }
    }

    pub(super) fn pause(self, call: TextToolCall, approval_id: ApprovalId) -> KernelOutcome {
        let checkpoint = TurnCheckpoint(Box::new(CheckpointData {
            owner: Owner::new(self.turn, &self.context.call),
            budget: self.turn.budget,
            limits: self.context.limits,
            deadline: self.deadline,
            timing: self.timing,
            pause_version: self.turn.state_version,
            restored: false,
            progress: self.progress,
            call,
            approval_id: approval_id.clone(),
            approval_binding: None,
        }));
        KernelOutcome::WaitingApproval {
            approval_id,
            checkpoint,
        }
    }
}
