//! `session-revert` 的回退编排：busy 短路、operation 分发、文件回退经 session-history、
//! 边界与视图重建、token 补偿、检查点入口与事件发布。

use context_management_contracts::session::MessageExt;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_runtime_contracts::TurnAdmissionScope;
use agent_runtime_contracts::execution_and_scheduling::VisibilityStatus;
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use context_management_contracts::SessionId;
use context_management_contracts::session::file_backup::DiffStats;
use context_management_contracts::session::service::{SessionHistoryService, SessionService};
use context_management_contracts::session::session_history::HistoryError;
use context_management_contracts::session::session_revert::{
    CheckpointRequest, PendingRevert, RevertError, RevertInfo, RevertOperation, RevertResult,
    SessionRevertApi, SessionRevertParams, SessionRevertedPayload,
};
use context_management_contracts::session::{MessageId, RewindMessageError, SessionError};
use context_management_contracts::session_management::compact::{
    CompactDirection, CompactRequest, CompactTrigger, CompactionFailure,
};
use context_management_contracts::session_management::service::compact::CompactService;
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::{BoxFuture, CancellationToken};
use model_access_contracts::ModelSelectionBackend;
use model_selection_contracts::services::ModelSelector;
use subagent_contracts::SubagentService;

use super::checkpoint::CheckpointManager;
use super::events::RevertEventPort;
use super::subagents::SubagentScope;
use super::tokens::{accumulated_tokens, append_accumulated_tokens};

/// 日志 target。
pub(crate) const LOG_TARGET: &str = "codeagent_session_revert";

/// 一次压缩请求的截止时间。
const COMPACT_TIMEOUT: Duration = Duration::from_secs(300);

/// TurnEnd 检查点的原因；压缩期也放行（见 [`super::checkpoint`]）。
const TURN_END_REASON: &str = "turn_end";

/// 会话回退业务实现：持有会话、session-history 与转录句柄、可选的运行时/压缩/选模服务、
/// per-session 串行锁、检查点管理器、两阶段标记与事件出口。
///
/// 串行语义：同一会话的回退在该会话的互斥锁内排队执行，防并发 revert-vs-revert 的文件回退
/// 与视图重建交错；不同会话互不阻塞。锁槽位按会话 ID 常驻进程内。
///
/// 可选依赖（absent 时的行为）：
/// - agent-runtime 缺席：不做 busy 短路，按不忙继续；
/// - compact 缺席：`summarize` / `summarize_up_to` 返回内部错误（区间压缩是唯一实现路径）；
/// - 选模服务缺席：`summarize` / `summarize_up_to` 返回 `model selector unavailable`；
/// - 子代理端口或 session-meta 缺席：回退后不做子代理回退标记（只记 debug），回退本身照常。
#[derive(Clone)]
pub struct SessionRevert {
    session: Arc<SessionService>,
    history: Arc<SessionHistoryService>,
    transcript: Arc<TranscriptService>,
    events: Arc<dyn RevertEventPort>,
    /// 运行时状态：busy 短路用；缺席时按不忙继续。
    agent_runtime: Option<Arc<AgentRuntimeService>>,
    /// 区间压缩：`summarize` / `summarize_up_to` 的实际执行者。
    compact: Option<Arc<CompactService>>,
    /// 会话当前模型：压缩请求必须携带本次使用的模型。
    model_selector: Option<Arc<ModelSelector>>,
    /// per-session 串行互斥锁表。
    locks: Arc<Mutex<HashMap<SessionId, Arc<tokio::sync::Mutex<()>>>>>,
    /// 轮内检查点：串行化、压缩期门控与截断点解析。
    checkpoint: CheckpointManager,
    /// 两阶段标记：boundary/视图回退已提交、内存截断尚未执行。
    pending: Arc<Mutex<HashMap<SessionId, PendingRevert>>>,
    /// 子代理范围：判定哪些子会话在锚点之后派发，回退时连带撤销它们的文件变更。
    subagent_scope: SubagentScope,
}

impl SessionRevert {
    /// 装配回退业务的必需依赖：会话、session-history、事件出口与转录。
    pub fn new(
        session: Arc<SessionService>,
        history: Arc<SessionHistoryService>,
        events: Arc<dyn RevertEventPort>,
        transcript: Arc<TranscriptService>,
    ) -> Self {
        Self {
            session,
            history,
            transcript,
            events,
            agent_runtime: None,
            compact: None,
            model_selector: None,
            locks: Arc::default(),
            checkpoint: CheckpointManager::new(),
            pending: Arc::default(),
            subagent_scope: SubagentScope::new(),
        }
    }

    /// 装入运行时状态服务：在场时启用 busy 短路。
    pub fn with_agent_runtime(mut self, agent_runtime: Arc<AgentRuntimeService>) -> Self {
        self.agent_runtime = Some(agent_runtime);
        self
    }

    /// 装入区间压缩服务：在场时启用 `summarize` / `summarize_up_to`。
    pub fn with_compact(mut self, compact: Arc<CompactService>) -> Self {
        self.compact = Some(compact);
        self
    }

    /// 装入选模服务：压缩请求按它取会话当前模型。
    pub fn with_model_selector(mut self, model_selector: Arc<ModelSelector>) -> Self {
        self.model_selector = Some(model_selector);
        self
    }

    /// 装入子代理端口：在场时回退能连带撤销「锚点之后派发的子会话」产出的文件变更。
    ///
    /// 端口缺席时这一步空操作（只记 debug），父会话自己的回退照常进行。
    pub fn with_subagent_scope(mut self, coordination: Arc<SubagentService>) -> Self {
        self.subagent_scope = self.subagent_scope.with_coordination(coordination);
        self
    }

    /// 取该会话的串行互斥锁；锁槽位按会话 ID 常驻。
    fn session_lock(&self, session_id: &SessionId) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.lock_locks();
        Arc::clone(
            locks
                .entry(session_id.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    fn lock_locks(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<SessionId, Arc<tokio::sync::Mutex<()>>>> {
        self.locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lock_pending(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, PendingRevert>> {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 记录两阶段标记：视图回退已提交，待下轮 prompt cleanup 执行内存截断。
    fn remember_pending(
        &self,
        session_id: &SessionId,
        message_id: &MessageId,
        part_id: Option<context_management_contracts::CheckpointId>,
    ) {
        // 标记在下轮 prompt cleanup 清除；当前架构里物理截断已由 `rewind_message` 完成，标记保留
        // 供会话控制器做两阶段过滤（依赖 session 插件提供 boundary-only 入口）。
        self.lock_pending().insert(
            session_id.clone(),
            PendingRevert {
                message_id: message_id.clone(),
                part_id,
            },
        );
    }

    /// 会话关闭或删除：丢弃该会话的串行锁槽位与两阶段回退标记。
    pub fn forget_session(&self, session_id: &SessionId) {
        self.lock_locks().remove(session_id);
        self.lock_pending().remove(session_id);
    }

    /// 会话是否正忙：`Busy` 与 `RequiresAction` 都视为不可回退。
    ///
    /// 运行时服务缺席或状态读取失败时按不忙继续：回退不应因为拿不到运行时状态而不可用，
    /// 也不应把状态读取失败当成对话空闲的强证据——这里只做降级并记 warn。
    ///
    /// 传输层用它把“忙”映射成独立状态码（409），业务层在锁内还会再确认一次，保证即使预检
    /// 与编排之间状态变化也不会产生副作用。
    pub fn is_busy(&self, session_id: &SessionId) -> bool {
        let Some(agent_runtime) = self.agent_runtime.as_ref() else {
            return false;
        };
        match agent_runtime.api.status(session_id) {
            Ok(snapshot) => is_busy_status(snapshot.agent_state.status),
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "session_revert_agent_status_unavailable",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    error_code = error.code(),
                    "session_revert_agent_status_unavailable"
                );
                false
            }
        }
    }

    /// busy 短路的返回值：只带原会话响应与空的回退详情。
    async fn busy_result(
        &self,
        session_id: &SessionId,
        message_id: &MessageId,
        operation: RevertOperation,
    ) -> Result<RevertResult, RevertError> {
        let session = self
            .session
            .api
            .get_session(session_id)
            .await
            .map_err(map_session_error)?;
        agent_telemetry::event!(
            Info,
            "session_revert_skipped_busy",
            session_id = session_id.as_str(),
            message_id = message_id.0.as_str(),
        );
        tracing::info!(
            target: LOG_TARGET,
            session_id = session_id.as_str(),
            message_id = message_id.0.as_str(),
            operation = operation_name(operation),
            "session_revert_skipped_busy"
        );
        Ok(RevertResult {
            session,
            revert: RevertInfo {
                message_id: message_id.clone(),
                operation,
                diff: None,
                removed_message_ids: Vec::new(),
            },
        })
    }

    /// `summarize` / `summarize_up_to`：转 compact 的区间压缩，提交后重新读取会话。
    ///
    /// 不执行文件回退与边界写入：压缩边界与摘要由 compact 提交，本插件只负责把回退请求翻译成
    /// 一次手工触发的区间压缩，并回传压缩后的会话快照。
    async fn summarize_locked(
        &self,
        session_id: &SessionId,
        message_id: &MessageId,
        operation: RevertOperation,
        feedback: Option<String>,
    ) -> Result<RevertResult, RevertError> {
        let compact = self
            .compact
            .as_ref()
            .ok_or_else(|| RevertError::Internal("compact service unavailable".to_string()))?;
        let model_selector = self
            .model_selector
            .as_ref()
            .ok_or_else(|| RevertError::Internal("model selector unavailable".to_string()))?;
        let choice = model_selector
            .current(session_id.as_str(), TurnAdmissionScope::Launcher)
            .map_err(|error| {
                RevertError::Internal(format!("model selection unavailable: {error}"))
            })?;
        let direction = summarize_direction(operation);
        let request = CompactRequest {
            operation_id: uuid::Uuid::new_v4().to_string(),
            trigger: CompactTrigger::Manual,
            custom_instructions: feedback,
            message_id: Some(message_id.clone()),
            direction: Some(direction),
            model: choice.model,
            deadline: Instant::now() + COMPACT_TIMEOUT,
            cancellation: CancellationToken::new(),
        };
        let started = Instant::now();
        let committed = compact
            .api
            .request_compaction(session_id, request)
            .await
            .map_err(map_compaction_failure)?;
        let session = self
            .session
            .api
            .get_session(session_id)
            .await
            .map_err(map_session_error)?;
        agent_telemetry::event!(
            Info,
            "session_revert_summarize_completed",
            session_id = session_id.as_str(),
            message_id = message_id.0.as_str(),
        );
        tracing::info!(
            target: LOG_TARGET,
            session_id = session_id.as_str(),
            message_id = message_id.0.as_str(),
            operation = operation_name(operation),
            direction = direction_name(direction),
            operation_id = committed.operation_id.as_str(),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "session_revert_summarize_completed"
        );
        Ok(RevertResult {
            session,
            revert: RevertInfo {
                message_id: message_id.clone(),
                operation,
                diff: None,
                removed_message_ids: Vec::new(),
            },
        })
    }

    /// 锁内执行回退编排。
    async fn revert_locked(
        &self,
        params: SessionRevertParams,
    ) -> Result<RevertResult, RevertError> {
        let started = Instant::now();
        let SessionRevertParams {
            session_id,
            message_id,
            part_id,
            operation,
            feedback,
        } = params;
        let operation = operation.unwrap_or_default();

        // busy 短路：忙会话跳过全部编排（含 summarize），不产生任何副作用。
        if self.is_busy(&session_id) {
            return self.busy_result(&session_id, &message_id, operation).await;
        }

        if matches!(
            operation,
            RevertOperation::Summarize | RevertOperation::SummarizeUpTo
        ) {
            return self
                .summarize_locked(&session_id, &message_id, operation, feedback)
                .await;
        }

        // `operation` 决定回退面：`both` 会话语义 + 文件语义，`code` 只回文件，`conversation` 只回
        // 会话。先读回退前的消息视图：定位 anchor（缺失即 NotFound，此时尚未产生任何副作用）。
        let view = self
            .session
            .api
            .get_session_messages(&session_id, None)
            .map_err(map_session_error)?;
        let Some(anchor) = view
            .messages
            .iter()
            .position(|message| message.head().id == message_id)
        else {
            return Err(RevertError::NotFound(format!(
                "message not found: {}",
                message_id.0
            )));
        };
        // 子代理回退标记的锚点时刻：取锚点消息自己的时间戳，回退后视图已被重建，这里先留一份。
        let anchor_timestamp = view.messages[anchor].head().timestamp.clone();
        // `code` 不动会话：不截断视图、不写回退边界、不做 token 补偿，`removedMessageIds` 为空。
        let reverts_conversation = matches!(
            operation,
            RevertOperation::Both | RevertOperation::Conversation
        );
        let removed_message_ids: Vec<MessageId> = if reverts_conversation {
            view.messages[anchor..]
                .iter()
                .map(|message| message.head().id.clone())
                .collect()
        } else {
            Vec::new()
        };
        let accumulated_tokens = if reverts_conversation {
            accumulated_tokens(&view.messages)
        } else {
            0
        };
        // 文件恢复只在 both/code 分支执行：经 session-history 的 revert_effects 编排，
        // diff 汇总由回退报告承接。失败只 warn、不中止回退（boundary/视图回退才是中止点）。
        let mut diff = None;
        if matches!(operation, RevertOperation::Both | RevertOperation::Code) {
            match self
                .history
                .api
                .revert_effects(&session_id, message_id.clone(), None)
                .await
            {
                Ok(report) => diff = report.diff_stats,
                Err(error) => {
                    agent_telemetry::event!(
                        Warn,
                        "session_revert_file_rollback_failed",
                        session_id = session_id.as_str(),
                    );
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = session_id.as_str(),
                        error_kind = history_error_kind(&error),
                        "session_revert_file_rollback_failed"
                    );
                }
            }
            // 子代理跑在独立会话里、自己不会回退消息：锚点之后派发的子会话产出的文件变更
            // 也要一并撤销，否则会留下「上文已消失、文件已改」的脏工作区。
            diff = merge_diff_stats(
                diff,
                self.revert_subagent_effects(&session_id, &anchor_timestamp)
                    .await,
            );
        } else {
            agent_telemetry::event!(
                Debug,
                "session_revert_file_rollback_skipped",
                session_id = session_id.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "session_revert_file_rollback_skipped"
            );
        }

        if reverts_conversation {
            // 回退边界与视图重建：session 插件当前只有 `rewind_message` 一个完整入口，它追加
            // revert_boundary 并重建内存视图；错误映射为 NotFound / Write。
            self.session
                .api
                .rewind_message(&session_id, message_id.clone(), None)
                .await
                .map_err(map_rewind_error)?;

            self.remember_pending(&session_id, &message_id, part_id.clone());

            // token 补偿：回退前视图的累计用量落成转录条目，失败只 warn、不影响回退结果。
            append_accumulated_tokens(&self.transcript, &session_id, accumulated_tokens).await;
        }

        // 回退完成通知：`code` 只回文件也算一次回退（会话未动，`removedMessageIds` 为空）。
        // 被移除消息的 `session-management/message/removed` 由 `rewind_message` 的视图重建路径逐条发布，本插件不
        // 重复发布（否则同一消息会有两条移除事件）。
        self.events
            .session_reverted(
                &session_id,
                SessionRevertedPayload {
                    message_id: message_id.clone(),
                    part_id: part_id.clone(),
                    snapshot: None,
                },
            )
            .await;

        // 用回退后的重建视图重算会话响应，保证调用方拿到截断后的会话。
        let session = self
            .session
            .api
            .get_session(&session_id)
            .await
            .map_err(map_session_error)?;

        let (files_changed, insertions, deletions) = diff
            .as_ref()
            .map(|stats| (stats.files_changed.len(), stats.insertions, stats.deletions))
            .unwrap_or((0, 0, 0));
        agent_telemetry::event!(
            Info,
            "session_revert_completed",
            session_id = session_id.as_str(),
            message_id = message_id.0.as_str(),
        );
        tracing::info!(
            target: LOG_TARGET,
            session_id = session_id.as_str(),
            message_id = message_id.0.as_str(),
            operation = operation_name(operation),
            removed_message_count = removed_message_ids.len(),
            accumulated_tokens,
            files_changed,
            insertions,
            deletions,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "session_revert_completed"
        );

        Ok(RevertResult {
            session,
            revert: RevertInfo {
                message_id,
                operation,
                diff,
                removed_message_ids,
            },
        })
    }

    /// 回退锚点之后派发的子会话产出的文件变更，返回合并后的 diff 统计。
    ///
    /// 子会话各自持有自己的文件变更记录（`file-backup` 按工具运行所在会话落库），但子会话不会
    /// 回退消息：父会话回退到锚点后，这些子会话的产出仍然留在工作区。这里按
    /// [`SubagentScope::children_after_anchor`] 的同一批子会话逐个调用 session-history 的
    /// `revert_effects`：用子会话的首条消息与当前最后一条消息夹出区间，撤销这段里的文件变更
    /// （子会话在锚点之后派发，它这一段的产出都落在被截断的窗口里）。
    ///
    /// 失败一律 fail-soft：读不到子会话视图只 debug，单个子会话回退失败只 warn，不影响父会话
    /// 已完成的回退。
    async fn revert_subagent_effects(
        &self,
        session_id: &SessionId,
        anchor_timestamp: &str,
    ) -> Option<DiffStats> {
        let children = self
            .subagent_scope
            .children_after_anchor(session_id, Some(anchor_timestamp))
            .await;
        if children.is_empty() {
            return None;
        }
        let mut merged = None;
        let mut reverted = 0_u32;
        for child in children {
            let Some((first, last)) = self.child_message_bounds(&child.session_id) else {
                agent_telemetry::event!(
                    Debug,
                    "session_revert_subagent_effects_view_unavailable",
                    session_id = child.session_id.as_str(),
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = child.session_id.as_str(),
                    depth = child.depth,
                    "session_revert_subagent_effects_view_unavailable"
                );
                continue;
            };
            match self
                .history
                .api
                .revert_effects(&child.session_id, first, Some(last))
                .await
            {
                Ok(report) => {
                    reverted = reverted.saturating_add(report.rolled_back);
                    merged = merge_diff_stats(merged, report.diff_stats);
                }
                Err(error) => {
                    agent_telemetry::event!(
                        Warn,
                        "session_revert_subagent_effects_failed",
                        session_id = child.session_id.as_str(),
                    );
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = child.session_id.as_str(),
                        depth = child.depth,
                        error_kind = history_error_kind(&error),
                        "session_revert_subagent_effects_failed"
                    );
                }
            }
        }
        // 只记计数，不记路径与文件内容。
        agent_telemetry::event!(
            Info,
            "session_revert_subagent_effects_reverted",
            session_id = session_id.as_str(),
        );
        tracing::info!(
            target: LOG_TARGET,
            session_id = session_id.as_str(),
            reverted,
            "session_revert_subagent_effects_reverted"
        );
        merged
    }

    /// 子会话的消息边界：首条与快照的最后一条。
    ///
    /// 回退只要「这次看到的这段」：`file_history` 的每条变更都带 `message_id`，`revert_effects`
    /// 用这两个边界换算成消息下标区间去夹；已经回退过的条目在库里标成 `reverted`，重复回退只会
    /// 计 `skipped`，不会二次撤销。
    fn child_message_bounds(&self, session_id: &SessionId) -> Option<(MessageId, MessageId)> {
        let view = self
            .session
            .api
            .get_session_messages(session_id, None)
            .ok()?;
        let first = view.messages.first()?.head().id.clone();
        let last = view.messages.last()?.head().id.clone();
        Some((first, last))
    }

    /// engine Stop hook 的 TurnEnd 入口：对会话最后一条消息落检查点。
    ///
    /// 监听器由 Cordis 适配器订阅，本方法只做业务：读取会话视图、取最后一条消息、组装检查点
    /// 请求并交给 `CheckpointManager`。失败只 warn（`checkpoint` 内部已记），不上抛给引擎。
    pub async fn on_turn_end(&self, session_id: &SessionId, step_id: Option<String>) {
        let message_id = match self.session.api.get_session_messages(session_id, None) {
            Ok(view) => view
                .messages
                .last()
                .map(|message| message.head().id.clone()),
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "session_revert_turn_end_view_unavailable",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    error_kind = session_error_kind(&error),
                    "session_revert_turn_end_view_unavailable"
                );
                return;
            }
        };
        let Some(message_id) = message_id else {
            agent_telemetry::event!(
                Debug,
                "session_revert_turn_end_without_messages",
                session_id = session_id.as_str(),
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = session_id.as_str(),
                "session_revert_turn_end_without_messages"
            );
            return;
        };
        let request = CheckpointRequest {
            session_id: session_id.clone(),
            message_id,
            reason: TURN_END_REASON.to_string(),
            label: None,
            cut_message_id: None,
            step_id,
        };
        // 失败已在检查点管理器内按 warn 记录；这里吞掉错误，避免把引擎流程带崩。
        let _ = self
            .checkpoint
            .run(&self.session, &self.history, request)
            .await;
    }
}

impl SessionRevertApi for SessionRevert {
    fn revert_session<'a>(
        &'a self,
        params: SessionRevertParams,
    ) -> BoxFuture<'a, Result<RevertResult, RevertError>> {
        Box::pin(async move {
            match self
                .session
                .api
                .session_exists(&params.session_id)
                .await
                .map_err(map_session_error)?
            {
                true => {}
                false => return Err(RevertError::NotFound("session not found".to_string())),
            }
            self.session
                .api
                .open_session(&params.session_id, None, None)
                .await
                .map_err(map_session_error)?;
            // per-session 串行：并发 revert 在该会话的互斥锁上排队，锁内执行完整编排。
            let lock = self.session_lock(&params.session_id);
            let _serial = lock.lock().await;
            self.revert_locked(params).await
        })
    }

    fn checkpoint<'a>(
        &'a self,
        request: CheckpointRequest,
    ) -> BoxFuture<'a, Result<(), RevertError>> {
        Box::pin(async move {
            self.checkpoint
                .run(&self.session, &self.history, request)
                .await
        })
    }

    fn set_compact_in_progress(&self, in_progress: bool) {
        self.checkpoint.set_compact_in_progress(in_progress);
    }

    fn pending_revert(&self, session_id: &SessionId) -> Option<PendingRevert> {
        self.lock_pending().get(session_id).cloned()
    }
}

/// 合并两份回退统计：文件去重、增删行数相加。
fn merge_diff_stats(base: Option<DiffStats>, incoming: Option<DiffStats>) -> Option<DiffStats> {
    match (base, incoming) {
        (None, None) => None,
        (Some(stats), None) | (None, Some(stats)) => Some(stats),
        (Some(mut base), Some(incoming)) => {
            for path in incoming.files_changed {
                if !base.files_changed.contains(&path) {
                    base.files_changed.push(path);
                }
            }
            base.insertions = base.insertions.saturating_add(incoming.insertions);
            base.deletions = base.deletions.saturating_add(incoming.deletions);
            Some(base)
        }
    }
}

/// 忙状态判定：`Busy` 与 `RequiresAction` 都不可回退。
pub(crate) fn is_busy_status(status: VisibilityStatus) -> bool {
    matches!(
        status,
        VisibilityStatus::Busy | VisibilityStatus::RequiresAction
    )
}

/// `summarize` → `From`（摘要分界消息起），`summarize_up_to` → `UpTo`（摘要分界消息之前）。
fn summarize_direction(operation: RevertOperation) -> CompactDirection {
    match operation {
        RevertOperation::SummarizeUpTo => CompactDirection::UpTo,
        // `summarize` 与其余 operation 不会走到这里（调用方已按 operation 分流）。
        RevertOperation::Summarize
        | RevertOperation::Both
        | RevertOperation::Code
        | RevertOperation::Conversation => CompactDirection::From,
    }
}

/// 会话读取/写入错误的映射：不存在保持 `NotFound`，其余按内部错误上报。
pub(crate) fn map_session_error(error: SessionError) -> RevertError {
    match error {
        SessionError::NotFound => RevertError::NotFound("session not found".to_string()),
        SessionError::Internal(message) => RevertError::Internal(message),
        other => RevertError::Internal(format!("session error: {other:?}")),
    }
}

/// `rewind_message` 的错误映射：锚点缺失按 `NotFound`，写入失败按 `Write`。
pub(crate) fn map_rewind_error(error: RewindMessageError) -> RevertError {
    match error {
        RewindMessageError::AnchorNotFound(message_id) => {
            RevertError::NotFound(format!("message not found: {}", message_id.0))
        }
        RewindMessageError::Write(_) => RevertError::Write("rewind_message failed".to_string()),
    }
}

/// 压缩失败的映射：取消与引擎/校验失败都按内部错误上报（HTTP 侧统一 500）。
pub(crate) fn map_compaction_failure(failure: CompactionFailure) -> RevertError {
    match failure {
        CompactionFailure::Aborted { .. } => {
            RevertError::Internal("compaction aborted".to_string())
        }
        CompactionFailure::Failed { error, .. } => {
            RevertError::Internal(format!("compaction failed: {error}"))
        }
    }
}

/// session-history 的错误映射：I/O 归 `Io`，其余（未知服务、服务内部失败）归内部错误。
pub(crate) fn map_history_error(error: HistoryError) -> RevertError {
    match error {
        HistoryError::Io(_) => RevertError::Io("session-history io failure".to_string()),
        HistoryError::UnknownService(service_key) => {
            RevertError::Internal(format!("unknown backup service: {service_key}"))
        }
        HistoryError::Service(service_key, _) => {
            RevertError::Internal(format!("backup service failed: {service_key}"))
        }
    }
}

/// 日志用的错误类别：只记类别，不记服务内部消息（可能含本机绝对路径）。
pub(crate) fn history_error_kind(error: &HistoryError) -> &'static str {
    match error {
        HistoryError::Io(_) => "io",
        HistoryError::UnknownService(_) => "unknown_service",
        HistoryError::Service(_, _) => "service",
    }
}

/// 日志用的会话错误类别。
pub(crate) fn session_error_kind(error: &SessionError) -> &'static str {
    match error {
        SessionError::NotFound => "not_found",
        SessionError::InvalidInput(_) => "invalid_input",
        SessionError::AlreadyExists => "already_exists",
        SessionError::StaleRevision { .. } => "stale_revision",
        SessionError::PersistenceDisabled => "persistence_disabled",
        SessionError::PersistenceFenced => "persistence_fenced",
        SessionError::FileAlreadyExists(_) => "file_already_exists",
        SessionError::Transcript(_) => "transcript",
        SessionError::CloseIncomplete(_) => "close_incomplete",
        SessionError::Internal(_) => "internal",
    }
}

/// 日志用的 operation 名称。
pub(crate) fn operation_name(operation: RevertOperation) -> &'static str {
    match operation {
        RevertOperation::Both => "both",
        RevertOperation::Code => "code",
        RevertOperation::Conversation => "conversation",
        RevertOperation::Summarize => "summarize",
        RevertOperation::SummarizeUpTo => "summarize_up_to",
    }
}

/// 日志用的压缩方向名称。
pub(crate) fn direction_name(direction: CompactDirection) -> &'static str {
    match direction {
        CompactDirection::UpTo => "up_to",
        CompactDirection::From => "from",
    }
}
