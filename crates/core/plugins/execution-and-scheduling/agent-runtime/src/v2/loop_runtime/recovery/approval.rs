//! 审批只能在工具前置扩展完成后、执行前移交。新宿主从会话记录恢复唯一待处理调用。

use crate::v2::loop_runtime::{
    LoopContext, LoopEngine,
    session::settlement::{session_service, transcript_digest, turn_receipt},
    tools::batch::ToolCall,
};
use crate::v2::runtime::recovery;
use agent_runtime_contracts::execution_and_scheduling::{RecoveryKey, RecoveryPhase};
use agent_runtime_contracts::services::execution_and_scheduling::events::BlockLocation;
use context_management_contracts::session::{Message, MessageBlock, MessageExt};
use core_runtime_services::recovery::{
    ApprovalBridge, ApprovalStatus, TurnBoundary, TurnPoint, with_turn_boundary,
};
use serde_json::Value;
use std::sync::{Arc, OnceLock};

pub(in crate::v2::loop_runtime) struct PendingCall {
    /// 等待恢复的唯一工具调用。
    call: ToolCall,
    /// 包含该调用的助手消息标识。
    message_id: String,
    /// 用于校验恢复边界的会话摘要。
    digest: String,
    /// 已成功完成的工具调用标识。
    completed: Vec<String>,
}

/// 核对已有会话记录并提取唯一待审批的工具调用。
pub(in crate::v2::loop_runtime) fn pending_call(
    messages: &[Message],
    first: &str,
) -> Option<PendingCall> {
    // Streaming providers can frame explanatory text before or after ToolUse.
    // All blocks of the saved assistant response must share one message ID.
    let Message::Assistant(last) = messages.last()? else {
        return None;
    };
    let id = &last.head.id.0;
    if id.is_empty() {
        return None;
    }
    let mut boundary = messages.len();
    let mut pending = None;
    for message in messages.iter().rev() {
        let Message::Assistant(assistant) = message else {
            break;
        };
        if assistant.head.id.0 != *id {
            break;
        }
        if assistant.is_api_error {
            return None;
        }
        boundary -= 1;
        for block in &assistant.content {
            match block {
                MessageBlock::ToolUse { id, name, input }
                    if pending.is_none()
                        && !id.as_str().trim().is_empty()
                        && !name.trim().is_empty() =>
                {
                    pending = Some(ToolCall {
                        id: id.as_str().to_owned(),
                        name: name.clone(),
                        arguments: input.clone(),
                        location: None,
                        result: None,
                    });
                }
                MessageBlock::Text { .. } | MessageBlock::Thinking { .. } => {}
                _ => return None,
            }
        }
    }
    let call = pending?;
    let (_, completed) = turn_receipt(&messages[..boundary], first)?;
    if completed.contains(&call.id) {
        return None;
    }
    Some(PendingCall {
        call,
        message_id: id.clone(),
        digest: transcript_digest(messages)?,
        completed,
    })
}

impl LoopEngine {
    /// 检查本次输入是否对应一条可恢复的审批记录。
    pub(in crate::v2::loop_runtime) fn has_saved_approval(&self, ctx: &LoopContext) -> bool {
        let Some(plugin) = self.plugin_ctx.as_ref() else {
            return false;
        };
        if !matches!(recovery::attempt(plugin,&ctx.input),Ok(Some(attempt)) if attempt > 1) {
            return false;
        }
        let Ok(service) = session_service(plugin) else {
            return false;
        };
        let Ok(Ok(view)) =
            service.call(|s, _| s.api.get_session_messages(&ctx.input.session_id, None))
        else {
            return false;
        };
        view.messages
            .iter()
            .find(|m| m.head().id.0 == ctx.input.submission_id.to_string())
            .is_some_and(|m| pending_call(&view.messages, &m.head().uuid).is_some())
    }

    /// 为可移交的单项调用准备审批状态。
    pub(in crate::v2::loop_runtime) fn stage_approval(
        &self,
        ctx: &LoopContext,
    ) -> Option<ApprovalBridge> {
        let [call] = ctx.turn().tools.calls.as_slice() else {
            return None;
        };
        if ctx.blocked()
            || ctx.progress.usage.unknown_requests > 0
            || !ctx.progress.errors.is_empty()
            || ctx.internal.recovery_attempt.is_none()
        {
            return None;
        }
        let location = call.location.clone()?;
        let service = session_service(self.plugin_ctx.as_ref()?).ok()?;
        let view = service
            .call(|s, _| s.api.get_session_messages(&ctx.input.session_id, None))
            .ok()?
            .ok()?;
        let pending = pending_call(&view.messages, ctx.internal.first_message_id.as_deref()?)?;
        if call.id != pending.call.id
            || call.name != pending.call.name
            || call.arguments != pending.call.arguments
            || location.message_id != pending.message_id
        {
            return None;
        }
        self.approval_bridge(ctx, &pending, location, None)
    }

    /// 核实审批记录并恢复待执行的调用。
    pub(in crate::v2::loop_runtime) fn restore_approval(
        &self,
        ctx: &mut LoopContext,
        mut pending: PendingCall,
    ) -> Result<(), ()> {
        let plugin = self.plugin_ctx.as_ref().ok_or(())?;
        let proof = Arc::new(OnceLock::new());
        let boundary = TurnBoundary::VerifyApproval {
            digest: pending.digest.clone(),
            call: pending.call.id.clone(),
            proof: proof.clone(),
        };
        with_turn_boundary(boundary, || {
            recovery::checkpoint(
                plugin,
                &ctx.input.session_id,
                &ctx.input.submission_id,
                Some(&ctx.input.run_id),
                RecoveryPhase::Running,
            )
        })
        .map_err(|_| ())?;
        let value = proof.get().ok_or(())?;
        let location: BlockLocation =
            serde_json::from_value(value.get("location").ok_or(())?.clone()).map_err(|_| ())?;
        if location.message_id != pending.message_id {
            return Err(());
        }
        let resume = value.get("tool").ok_or(())?.clone();
        let bridge = self
            .approval_bridge(ctx, &pending, location.clone(), Some(resume))
            .ok_or(())?;
        pending.call.location = Some(location);
        ctx.internal.resumed_call = Some(pending.call);
        ctx.internal.approval = Some(bridge);
        Ok(())
    }

    /// 关联审批状态、工具位置和可选的恢复数据。
    fn approval_bridge(
        &self,
        ctx: &LoopContext,
        pending: &PendingCall,
        location: BlockLocation,
        resume: Option<Value>,
    ) -> Option<ApprovalBridge> {
        let plugin = self.plugin_ctx.clone()?;
        let key = RecoveryKey {
            session_id: ctx.input.session_id.clone(),
            submission_id: ctx.input.submission_id.clone(),
            attempt: ctx.internal.recovery_attempt?,
        };
        let run = ctx.input.run_id.clone();
        let call = pending.call.id.clone();
        let usage = &ctx.progress.usage.known;
        // The completed model request is charged now. This open turn and its
        // pending tool are charged exactly once at finalization by the winner.
        let point = TurnPoint {
            digest: pending.digest.clone(),
            completed_calls: pending.completed.clone(),
            turns: u32::try_from(ctx.progress.turns.len()).ok()?,
            tokens: usage.prompt_tokens.checked_add(usage.completion_tokens)?,
            tools: usage.tool_calls,
        };
        Some(ApprovalBridge::new(resume, move |proof| {
            let boundary = match proof {
                Some(tool) => TurnBoundary::AwaitApproval {
                    point: point.clone(),
                    call: call.clone(),
                    proof: serde_json::json!({"location":location,"tool":tool}),
                },
                None => TurnBoundary::ResolveApproval(call.clone()),
            };
            recovery::approval_transition(&plugin, &key, &run, boundary)
        }))
    }

    /// 结算审批状态，返回当前宿主能否继续处理。
    pub(in crate::v2::loop_runtime) fn settle_approval(&self, ctx: &mut LoopContext) -> bool {
        let Some(bridge) = ctx.internal.approval.take() else {
            return true;
        };
        if bridge.status() == ApprovalStatus::Pending {
            // Cancellation can drop the caller before the permission worker.
            if ctx.is_cancelled() {
                bridge.disarm();
            } else {
                bridge.invalidate();
            }
        }
        match bridge.status() {
            ApprovalStatus::Resolved => true,
            ApprovalStatus::Initial if bridge.resume().is_none() => true,
            ApprovalStatus::Transferred => {
                ctx.internal.handed_off = true;
                ctx.request_stop("host_handoff");
                false
            }
            _ => {
                self.invalidate_approval(ctx);
                false
            }
        }
    }

    /// 将无法确认的审批恢复标为失效。
    pub(in crate::v2::loop_runtime) fn invalidate_approval(&self, ctx: &mut LoopContext) {
        ctx.request_stop("approval_recovery_invalid");
        if let Some(plugin) = self.plugin_ctx.as_ref() {
            let _ = recovery::checkpoint(
                plugin,
                &ctx.input.session_id,
                &ctx.input.submission_id,
                Some(&ctx.input.run_id),
                RecoveryPhase::NeedsReview,
            );
        }
    }
}

/// 判断取消是否早于审批授权。
pub(in crate::v2::loop_runtime) fn cancelled_before_grant(ctx: &LoopContext) -> bool {
    let Some(bridge) = ctx
        .internal
        .approval
        .as_ref()
        .filter(|_| ctx.is_cancelled())
    else {
        return false;
    };
    if bridge.status() == ApprovalStatus::Pending {
        bridge.disarm();
    }
    bridge.status() == ApprovalStatus::Resolved && !bridge.admitted()
}

/// 判断审批状态是否要求跳过本地完成通知。
pub(in crate::v2::loop_runtime) fn skip_completion(ctx: &LoopContext) -> bool {
    ctx.internal
        .approval
        .as_ref()
        .is_some_and(|bridge| match bridge.status() {
            ApprovalStatus::Initial => bridge.resume().is_some(),
            ApprovalStatus::Resolved => false,
            _ => true,
        })
}
