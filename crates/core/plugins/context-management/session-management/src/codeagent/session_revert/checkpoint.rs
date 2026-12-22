//! 轮内检查点：串行化、压缩期门控、截断点解析，转发 session-history 的 `record_checkpoint`。
//!
//! 设计见 `sr.session-revert.intra-turn-checkpoint`：engine Stop hook 按节奏触发检查点，
//! session-revert 是调用边界——负责“排队串行 / compact 门控 / 截断点回溯”，具体快照收敛由
//! session-history 分发给各变更服务的 `checkpoint` 钩子完成。
//!
//! 触发方（Cordis 适配器）：
//! - `agent-runtime/loop-stage` 的 `TurnEnd` → [`super::SessionRevert::on_turn_end`]；
//! - `compaction/started` / `compaction/ended` → `set_compact_in_progress(true/false)`。

use context_management_contracts::session::MessageExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use context_management_contracts::SessionId;
use context_management_contracts::session::service::{SessionHistoryService, SessionService};
use context_management_contracts::session::session_revert::{CheckpointRequest, RevertError};
use context_management_contracts::session::{Message, MessageId};

use super::session_revert::{LOG_TARGET, history_error_kind, map_history_error, map_session_error};

/// 压缩期间恒放行的检查点原因（用户消息不可跳过）。
const USER_MESSAGE_REASON: &str = "user_message";

/// 检查点管理器：串行化 + 压缩期门控 + 截断点解析 + 转发。
///
/// 串行化为单锁实现（相当于内部 Promise 队列的首尾相接），保证同一时刻只有一次检查点在
/// session-history 中执行；不同会话的检查点也共用该队列，符合“所有 checkpoint 调用串行化”。
///
/// engine 轮收口侧“排空积压”（`awaitQueue`）属引擎语义：引擎在收口前等待它发出的检查点返回，
/// 这里只保证同一时刻一次转发，不额外缓存请求。
#[derive(Clone)]
pub(crate) struct CheckpointManager {
    /// 检查点串行锁。
    serial: Arc<tokio::sync::Mutex<()>>,
    /// 压缩期标记：为真期间跳过非 `user_message` 检查点。
    compact_in_progress: Arc<AtomicBool>,
}

impl CheckpointManager {
    pub(crate) fn new() -> Self {
        Self {
            serial: Arc::new(tokio::sync::Mutex::new(())),
            compact_in_progress: Arc::new(AtomicBool::new(false)),
        }
    }

    /// 切换压缩期标记（压缩开始/结束时由 compact 侧事件驱动）。
    pub(crate) fn set_compact_in_progress(&self, in_progress: bool) {
        self.compact_in_progress
            .store(in_progress, Ordering::SeqCst);
    }

    fn is_compact_in_progress(&self) -> bool {
        self.compact_in_progress.load(Ordering::SeqCst)
    }

    /// 处理一次检查点请求：锁内完成门控、截断点解析与转发。
    ///
    /// 失败按 `RevertError` 返回，调用方（engine Stop hook 的接线方）按 warn 降级消费，
    /// 不中断引擎流程。
    pub(crate) async fn run(
        &self,
        session: &Arc<SessionService>,
        history: &Arc<SessionHistoryService>,
        request: CheckpointRequest,
    ) -> Result<(), RevertError> {
        let _serial = self.serial.lock().await;

        // 压缩期为半替换的消息数组窗口：非用户消息检查点跳过（user_message 恒放行）。
        if self.is_compact_in_progress() && request.reason != USER_MESSAGE_REASON {
            agent_telemetry::event!(
                Debug,
                "session_revert_checkpoint_skipped_compact",
                session_id = request.session_id.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = request.session_id.as_str(),
                reason = request.reason.as_str(),
                "session_revert_checkpoint_skipped_compact"
            );
            return Ok(());
        }

        // 截断点未提供时回溯最后一条 assistant/user 消息；截断点规则与 compact 的边界条目
        // （`CompactBoundary` / `RevertBoundary`）按角色回溯即可跳过，它们不是对话角色。
        let cut_message_id = match request.cut_message_id.clone() {
            Some(cut_message_id) => Some(cut_message_id),
            None => resolve_cut_message_id(session, &request.session_id, &request.message_id)?,
        };

        match history
            .api
            .record_checkpoint(
                &request.session_id,
                request.message_id.clone(),
                &request.reason,
                request.label.as_deref(),
                cut_message_id,
                request.step_id.as_deref(),
            )
            .await
        {
            Ok(()) => Ok(()),
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "session_revert_checkpoint_failed",
                    session_id = request.session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = request.session_id.as_str(),
                    reason = request.reason.as_str(),
                    error_kind = history_error_kind(&error),
                    "session_revert_checkpoint_failed"
                );
                Err(map_history_error(error))
            }
        }
    }
}

/// 从 `message_id` 向前回溯最后一条 assistant/user 消息作为截断点。
///
/// 消息不在当前视图内时返回 `None`（调用方不需要截断）；会话读取失败按会话错误返回。
fn resolve_cut_message_id(
    session: &Arc<SessionService>,
    session_id: &SessionId,
    message_id: &MessageId,
) -> Result<Option<MessageId>, RevertError> {
    let view = session
        .api
        .get_session_messages(session_id, None)
        .map_err(map_session_error)?;
    let Some(anchor) = view
        .messages
        .iter()
        .position(|message| &message.head().id == message_id)
    else {
        return Ok(None);
    };
    Ok(view.messages[..=anchor]
        .iter()
        .rev()
        .find(|message| matches!(message, Message::Assistant(_) | Message::User(_)))
        .map(|message| message.head().id.clone()))
}
