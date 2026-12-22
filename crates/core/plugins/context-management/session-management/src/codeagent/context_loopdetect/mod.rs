//! `context-loopdetect`：模型输出的复读检测（内容复读 + 工具复读）。
//!
//! # 职责边界
//!
//! 本组件只做检测：累积模型流式输出、按触发节流跑双层 SAM 检测、维护工具调用的滑动窗口，
//! 并产出检测结果、纠偏反馈文案、恢复决策与 `loop.detected` 信号载荷。检测本身是纯内存
//! 计算；纠偏反馈的消息注入经 `SessionService`（可选依赖）完成。
//!
//! 触发形态（依用户裁决）：订阅模型请求的 hook 点位，而不是由 query 主循环直调——
//! `model-chunk/received` 的 `TextDelta` / `ReasoningDelta` 进内容检测，`BlockCompleted` 的
//! `ToolUse` 块进工具检测。
//!
//! # 恢复链路
//!
//! 命中后 `recover` 给出 L1/L2 级别并登记"本轮中止"：适配层取消在途请求、返回 hook 错误，
//! 并在续推询问里要求宿主重试该轮；纠偏反馈在下一轮 `BeforeTurnStart` 经 `SessionService`
//! 写成 `<system-reminder>` 用户消息，同时为中止轮未执行的工具调用补齐合成 tool_result。
//! `AfterTurnEnd` 消费中止登记并驱动自愈（非复读轮清零计数、工具复读连续 15 轮非复读清零），
//! `BeforeLoopStart` 清理本轮检测中间态。
//!
//! NOTE(context-loopdetect-compact-terminate)：compact 压缩轮命中的 terminate 语义已落地——直接
//! 终止本次请求且不重试，因此无需动作。若压缩轮改走其它恢复路径（例如允许重试），回看此处与
//! `LoopRecoveryAction` 的级别映射。
//! idle 超时与复读同时命中时按 idle 处理，终止恢复流程。命中同时发布 `session-management/loop/detected` 领域事件，
//! 由宿主投影成公开 SSE。
//!
//! # 无需动作（如实记录）
//!
//! - NOTE(context-loopdetect-telemetry)：事件总线 emit 不再等待——团队已定可观测统一由
//!   `tracing` 承载；observability 契约只提供操作记录与查询、没有面向插件的任意事件发布接口，
//!   且 `loop.detected` 的平台 SSE 已由领域事件 + 宿主映射覆盖，因此无需动作。若将来事件总线
//!   成为唯一遥测出口，回看此处与 `observe_detection` 一并迁移。

mod content;
mod feedback;
mod filters;
mod sam;
mod state;
mod tool_call;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use context_management_contracts::SessionId;
use context_management_contracts::context::context_loopdetect::{
    ContentDeltaKind, ContextLoopdetectApi, LoopDetectedSignal, LoopDetectionResult,
    LoopDetectorConfig, LoopLevel, LoopRecoveryAction, LoopTurnOutcome, LoopType,
    ModelOutputOutcome, ModelOutputSignal, SessionLoopState, ToolCallLoopConfig,
};
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{
    ConversationMessage, ConversationMessageExt, Message, MessageBlock, MessageExt, MessageHead,
    MessageHeadExt,
};

use self::state::SessionStore;

/// 本插件的日志 target：按 `codeagent_context_loopdetect=debug` 过滤。
pub(crate) const LOG_TARGET: &str = "codeagent_context_loopdetect";

/// 复读检测器。
///
/// 配置与状态都以 `Arc` 共享，克隆只是新增一个句柄：Cordis 适配层把同一份实例交给事件订阅方
/// 与服务消费方，状态不分裂。
#[derive(Clone)]
pub struct ContextLoopdetect {
    config: Arc<LoopDetectorConfig>,
    tool_config: Arc<ToolCallLoopConfig>,
    store: Arc<SessionStore>,
    /// 纠偏反馈的注入通道；缺席时检测照常、只不写会话。
    session: Option<Arc<SessionService>>,
    /// 模型请求的 Agent 标识 → 会话：由轮次生命周期登记，分片 hook 据此归因。
    agent_sessions: Arc<Mutex<HashMap<String, SessionId>>>,
    /// 模型请求的 Agent 标识 → 请求来源：`pre/model-request` 登记，用于 compact 轮终止。
    agent_sources: Arc<Mutex<HashMap<String, String>>>,
    /// 会话 → 当前模型请求的序号与键：每次 `pre/model-request` 前进一次，
    /// 让内容检测按"一次模型响应"重置流式历史，避免命中缓存跨轮复用。
    request_keys: Arc<Mutex<HashMap<String, (u64, String)>>>,
}

impl ContextLoopdetect {
    /// 用配置构造检测器。
    pub fn new(config: LoopDetectorConfig, tool_config: ToolCallLoopConfig) -> Self {
        Self {
            config: Arc::new(config),
            tool_config: Arc::new(tool_config),
            store: Arc::new(SessionStore::new()),
            session: None,
            agent_sessions: Arc::new(Mutex::new(HashMap::new())),
            agent_sources: Arc::new(Mutex::new(HashMap::new())),
            request_keys: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// 注入会话服务：纠偏反馈经它写入会话；不给时只检测、不注入。
    pub fn with_session(mut self, session: Arc<SessionService>) -> Self {
        self.session = Some(session);
        self
    }

    /// 把纠偏反馈写成一条以 `<system-reminder>` 开头的用户消息。
    ///
    /// 注入失败只记 warn（fail-open）：检测与中止仍然生效，不因会话写入失败改变控制流。
    pub async fn inject_feedback(&self, session_id: &SessionId, text: &str) {
        let Some(session) = &self.session else {
            agent_telemetry::event!(
                Debug,
                "loop_feedback_injection_unavailable",
                session_id = &session_id,
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = %session_id,
                "loop_feedback_injection_unavailable"
            );
            return;
        };
        let mut body = ConversationMessage::new(vec![MessageBlock::Text {
            text: text.to_owned(),
        }]);
        body.head = MessageHead::new();
        body.subtype = Some(FEEDBACK_SUBTYPE.to_owned());
        if session
            .api
            .append_message(session_id, Message::User(body), None)
            .await
            .is_err()
        {
            agent_telemetry::event!(
                Warn,
                "loop_feedback_injection_failed",
                session_id = &session_id,
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                "error.type" = "message_write",
                "loop_feedback_injection_failed"
            );
        }
    }

    /// 追加流式增量并检测（时间戳由调用方给出，便于测试固定时钟）。
    pub fn check_content_at(
        &self,
        now_ms: u64,
        session_id: &SessionId,
        message_id: &str,
        kind: ContentDeltaKind,
        delta: &str,
    ) -> LoopDetectionResult {
        if !self.config.enabled {
            return LoopDetectionResult::none();
        }
        let result = self.store.with_entry(
            session_id,
            &self.config,
            &self.tool_config,
            now_ms,
            |entry| entry.content.check(now_ms, message_id, kind, delta),
        );
        if result.detected {
            self.observe_detection(session_id, &result);
        }
        result
    }

    /// 记录一次工具调用并检测（时间戳由调用方给出，便于测试固定时钟）。
    pub fn check_tool_call_at(
        &self,
        now_ms: u64,
        session_id: &SessionId,
        tool_name: &str,
        input: &serde_json::Value,
    ) -> LoopDetectionResult {
        if !self.tool_config.enabled {
            return LoopDetectionResult::none();
        }
        let result = self.store.with_entry(
            session_id,
            &self.config,
            &self.tool_config,
            now_ms,
            |entry| entry.tool.check(now_ms, tool_name, input),
        );
        if result.detected {
            self.observe_detection(session_id, &result);
        }
        result
    }

    /// 命中后的观测：tracing 结构化字段。
    ///
    /// 复读对象是模型输出，按日志规则只记字符数，不记内容。
    fn observe_detection(&self, session_id: &SessionId, result: &LoopDetectionResult) {
        let state = self.store.snapshot(session_id);
        let retry_count = match result.r#type {
            Some(LoopType::ChantingIdenticalSentences) => state.content_retry_count,
            Some(LoopType::ConsecutiveIdenticalToolCalls) => state.tool_retry_count,
            None => 0_u32,
        };
        let level = feedback::level_for_retry(retry_count);
        agent_telemetry::event!(Warn, "loop_detected", session_id = &session_id);
        tracing::warn!(
            target: LOG_TARGET,
            session_id = %session_id,
            loop_type = result.r#type.map(LoopType::as_str).unwrap_or("unknown"),
            level = level.as_str(),
            retry_count = retry_count,
            count = result.count,
            detail_chars = result.detail.as_deref().map(str::len).unwrap_or(0_usize),
            "loop_detected"
        );
        // NOTE(context-loopdetect-telemetry)：`loop.detected` 不再等事件总线——可观测统一由
        // `tracing` 承载，设计遥测表的 {sessionID, message, level, retryCount, count} 都已作为
        // 结构化字段落在这里；`detail` 属模型输出，按日志规则不落盘，因此无需动作。若将来事件
        // 总线成为唯一遥测出口，回看此处在发布侧补齐 `detail`。
    }

    /// 登记 Agent → 会话：轮次开始时由生命周期事件给出。
    pub fn bind_agent(&self, agent_id: &str, session_id: &SessionId) {
        let mut agents = self
            .agent_sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        agents.insert(agent_id.to_owned(), session_id.clone());
    }

    /// 解析模型请求所属会话：优先使用请求自带的会话标识，缺失时按 Agent 映射兜底。
    pub fn resolve_session(
        &self,
        session_id: Option<&str>,
        agent_id: Option<&str>,
    ) -> Option<SessionId> {
        if let Some(session_id) = session_id.filter(|value| !value.is_empty()) {
            return Some(SessionId::new(session_id));
        }
        agent_id.and_then(|agent_id| self.session_of_agent(agent_id))
    }

    /// 由模型请求的 Agent 标识反查会话。
    pub fn session_of_agent(&self, agent_id: &str) -> Option<SessionId> {
        self.agent_sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(agent_id)
            .cloned()
    }

    /// 终止恢复流程：清除重试许可并置放养，后续检测短路。
    fn mark_terminated(&self, session_id: &SessionId) {
        self.store.with_entry(
            session_id,
            &self.config,
            &self.tool_config,
            now_ms(),
            |entry| {
                entry.clear_retry();
                entry.content.set_skip_detection(true);
                entry.tool.set_skip_detection(true);
            },
        );
    }

    /// 会话关闭时释放状态与它的 Agent 归属。
    pub fn on_session_closed(&self, session_id: &SessionId) {
        self.store.remove(session_id);
        let mut agents = self
            .agent_sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let removed: Vec<String> = agents
            .iter()
            .filter(|(_, bound)| *bound == session_id)
            .map(|(agent, _)| agent.clone())
            .collect();
        agents.retain(|_, bound| bound != session_id);
        let mut sources = self
            .agent_sources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // 请求来源与请求键的路由键可能是会话本身（分片带 `session_id` 时），也可能是 Agent。
        sources.remove(session_id.as_str());
        self.request_keys
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(session_id.as_str());
        for agent in removed {
            sources.remove(&agent);
        }
    }

    /// 登记模型请求的 Agent 与请求来源；`compact` 轮命中后直接终止、不重试。
    pub fn bind_request_source(&self, agent_id: &str, source: &str) {
        let mut sources = self
            .agent_sources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sources.insert(agent_id.to_owned(), source.to_owned());
    }

    /// 为一次新的模型请求生成稳定键：会话 + 自增序号。
    pub fn begin_request(&self, key: &str) -> String {
        let mut keys = self
            .request_keys
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = keys.entry(key.to_owned()).or_insert((0_u64, String::new()));
        entry.0 = entry.0.saturating_add(1_u64);
        entry.1 = format!("{key}:{}", entry.0);
        entry.1.clone()
    }

    /// 读取会话当前模型请求的键；没有登记时用 `{key}:0` 兜底。
    pub fn current_request_key(&self, key: &str) -> String {
        self.request_keys
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(key)
            .map(|(_, value)| value.clone())
            .unwrap_or_else(|| format!("{key}:0"))
    }

    /// 读取 Agent 当前的请求来源。
    pub fn request_source(&self, agent_id: &str) -> Option<String> {
        self.agent_sources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(agent_id)
            .cloned()
    }

    /// 暂存待注入的纠偏反馈，由下一次轮次开始写入会话。
    pub fn stash_feedback(&self, session_id: &SessionId, text: String) {
        self.store.with_entry(
            session_id,
            &self.config,
            &self.tool_config,
            now_ms(),
            |entry| entry.stash_feedback(text),
        );
    }

    /// 取走待注入的纠偏反馈。
    pub fn take_feedback(&self, session_id: &SessionId) -> Option<String> {
        self.store.with_entry(
            session_id,
            &self.config,
            &self.tool_config,
            now_ms(),
            |entry| entry.take_feedback(),
        )
    }

    /// 立即注入暂存的纠偏反馈（命中中止时调用；会话服务缺席时为空操作）。
    pub async fn flush_feedback(&self, session_id: &SessionId) {
        if let Some(text) = self.take_feedback(session_id) {
            self.inject_feedback(session_id, &text).await;
        }
    }

    /// 中止后清掉本轮命中缓存与流式历史。
    ///
    /// 中止的那次请求已经结束，命中缓存不能带到下一次模型响应里，否则下一轮的第一个分片
    /// 就会命中陈旧结果、立刻再次中止。重试计数、放养标志与工具调用窗口保持不变。
    pub fn reset_after_abort(&self, session_id: &SessionId) {
        let now = now_ms();
        self.store
            .with_entry(session_id, &self.config, &self.tool_config, now, |entry| {
                entry.content.clear_hit_cache(now);
                entry.tool.clear_hit_cache();
            });
    }

    /// 清除重试许可（重试轮已经开始，或恢复被终止）。
    pub fn clear_retry(&self, session_id: &SessionId) {
        self.store.with_entry(
            session_id,
            &self.config,
            &self.tool_config,
            now_ms(),
            |entry| entry.clear_retry(),
        );
    }
}

/// 纠偏反馈消息的来源细分。
pub const FEEDBACK_SUBTYPE: &str = "loop_detected";

/// 未执行工具调用的合成结果文案（`needsFollowUp`）。
pub const SKIPPED_TOOL_RESULT_TEXT: &str = "[Loop detected — tool execution skipped]";

/// 终止恢复流程的请求来源：compact 压缩轮不再重试。
pub const COMPACT_QUERY_SOURCE: &str = "compact";

/// 单会话检测状态的内存上限（说明性常量，供文档与评审核对，不参与运行时判断）。
///
/// 稳态占用（每个活跃会话）：流式历史峰值 `stream_history_max_chars`（默认 5 万字符，
/// 英文约 50 KiB、中文约 150 KiB），一段输出结束后收缩到 8 KiB；工具窗口 16 条
/// `(u32, u64)` 记录，约 256 B；命中缓存与反馈文案各不超过 200 字符。
/// 会话关闭（含删除：删除会先 close 再 delete）时整条记录连同 Agent 映射一起释放，
/// 因此总量只随活跃会话数增长，不随轮次或累计会话数增长。
pub const SESSION_STATE_MEMORY_NOTE: &str =
    "per-session history cap 50k chars, shrunk to 8KiB after each message; tool window 16 records";

/// 复读中止后最多要求重试的轮数：L1、L2 各一次，之后在本用户轮次内放养。
///
/// 引擎不限制同一错误的重试次数，重试策略由本插件按业务规则决定。
pub const MAX_LOOP_RETRIES: u32 = 2_u32;

impl Default for ContextLoopdetect {
    fn default() -> Self {
        Self::new(LoopDetectorConfig::default(), ToolCallLoopConfig::default())
    }
}

impl ContextLoopdetectApi for ContextLoopdetect {
    fn config(&self) -> LoopDetectorConfig {
        (*self.config).clone()
    }

    fn check_content(
        &self,
        session_id: &SessionId,
        message_id: &str,
        kind: ContentDeltaKind,
        delta: &str,
    ) -> LoopDetectionResult {
        self.check_content_at(now_ms(), session_id, message_id, kind, delta)
    }

    fn check_tool_call(
        &self,
        session_id: &SessionId,
        tool_name: &str,
        input: &serde_json::Value,
    ) -> LoopDetectionResult {
        self.check_tool_call_at(now_ms(), session_id, tool_name, input)
    }

    fn feedback_text(&self, level: LoopLevel, loop_type: LoopType, detail: Option<&str>) -> String {
        feedback::feedback_text(level, loop_type, detail)
    }

    fn loop_detected_message(&self, repeated: bool) -> &'static str {
        if repeated {
            feedback::LOOP_DETECTED_AGAIN_MESSAGE
        } else {
            feedback::LOOP_DETECTED_MESSAGE
        }
    }

    fn loop_detected_signal(
        &self,
        session_id: &SessionId,
        result: &LoopDetectionResult,
    ) -> Option<LoopDetectedSignal> {
        let loop_type = result.r#type?;
        let state = self.store.snapshot(session_id);
        let retry_count = match loop_type {
            LoopType::ChantingIdenticalSentences => state.content_retry_count,
            LoopType::ConsecutiveIdenticalToolCalls => state.tool_retry_count,
        };
        let level = feedback::level_for_retry(retry_count);
        // 首次命中不注入复读对象，再次命中才带 detail（与设计一致）。
        let detail = match level {
            LoopLevel::Warning => None,
            LoopLevel::Error => result.detail.clone(),
        };
        Some(LoopDetectedSignal {
            message: feedback::detected_message(level).to_owned(),
            level,
            retry_count,
            detail,
            count: result.count,
        })
    }

    fn set_skip_detection(&self, session_id: &SessionId, skip: bool) {
        self.store.with_entry(
            session_id,
            &self.config,
            &self.tool_config,
            now_ms(),
            |entry| {
                entry.content.set_skip_detection(skip);
                entry.tool.set_skip_detection(skip);
            },
        );
    }

    fn reset(&self, session_id: &SessionId) {
        let now = now_ms();
        self.store
            .with_entry(session_id, &self.config, &self.tool_config, now, |entry| {
                entry.content.reset(now);
                entry.tool.reset();
            });
    }

    fn record_turn(&self, session_id: &SessionId, tool_loop_turn: bool, content_loop_turn: bool) {
        let now = now_ms();
        self.store
            .with_entry(session_id, &self.config, &self.tool_config, now, |entry| {
                entry.content.record_turn(content_loop_turn);
                entry.tool.record_turn(tool_loop_turn);
            });
    }

    fn session_state(&self, session_id: &SessionId) -> SessionLoopState {
        self.store.snapshot(session_id)
    }

    fn recover(&self, session_id: &SessionId, result: &LoopDetectionResult) -> LoopRecoveryAction {
        let Some(loop_type) = result.r#type else {
            return LoopRecoveryAction::Continue;
        };
        if !result.detected {
            return LoopRecoveryAction::Continue;
        }
        self.store.with_entry(
            session_id,
            &self.config,
            &self.tool_config,
            now_ms(),
            |entry| {
                // 本轮已经中止过一次：同一轮的后续命中不再重复注入与中止（检测缓存会
                // 持续返回同一命中，宿主收到错误后即结束本轮）。
                if entry.pending.is_some() {
                    return LoopRecoveryAction::Continue;
                }
                // 检测入口已经在命中时累加过重试次数，这里读到的就是本轮级别。
                let retry_count = entry.retry_count(loop_type);
                let level = feedback::level_for_retry(retry_count);
                entry.note_pending(loop_type);
                if level == LoopLevel::Error {
                    // L2：本用户轮次内不再检测复读，让这次更强纠偏后的重试自由发挥；
                    // 新的用户输入（`on_loop_start`）会重新武装检测。
                    entry.content.set_skip_detection(true);
                    entry.tool.set_skip_detection(true);
                }
                agent_telemetry::event!(Warn, "loop_recovery_decision", session_id = &session_id);
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    loop_type = loop_type.as_str(),
                    level = level.as_str(),
                    retry_count = retry_count,
                    count = result.count,
                    action = "abort",
                    "loop_recovery_decision"
                );
                LoopRecoveryAction::Abort { level, loop_type }
            },
        )
    }

    fn on_turn_end(&self, session_id: &SessionId) -> LoopTurnOutcome {
        let outcome = self.store.with_entry(
            session_id,
            &self.config,
            &self.tool_config,
            now_ms(),
            |entry| {
                let before_content = entry.content.retry_count();
                let before_tool = entry.tool.retry_count();
                let pending = entry.take_pending();
                entry.content.record_turn(matches!(
                    pending,
                    Some(LoopType::ChantingIdenticalSentences)
                ));
                entry.tool.record_turn(matches!(
                    pending,
                    Some(LoopType::ConsecutiveIdenticalToolCalls)
                ));
                let state = entry.snapshot();
                let self_healed = pending.is_none()
                    && (before_content > 0_u32 || before_tool > 0_u32)
                    && state.content_retry_count == 0_u32
                    && state.tool_retry_count == 0_u32;
                LoopTurnOutcome {
                    retried: pending.is_some(),
                    self_healed,
                    content_retry_count: state.content_retry_count,
                    tool_retry_count: state.tool_retry_count,
                    non_tool_loop_turns: state.non_tool_loop_turns,
                    skip_detection: state.skip_detection,
                }
            },
        );
        outcome
    }

    fn on_loop_start(&self, session_id: &SessionId) {
        self.reset(session_id);
        // 新用户输入是新一轮的起点：重新武装检测，L2 的放养只在同一用户轮次内生效。
        self.store.with_entry(
            session_id,
            &self.config,
            &self.tool_config,
            now_ms(),
            |entry| {
                entry.content.set_skip_detection(false);
                entry.tool.set_skip_detection(false);
            },
        );
    }

    fn on_model_output(
        &self,
        session: Option<&str>,
        agent_id: Option<&str>,
        signal: &ModelOutputSignal,
    ) -> ModelOutputOutcome {
        let none = ModelOutputOutcome {
            action: LoopRecoveryAction::Continue,
            signal: None,
        };
        let Some(session_id) = self.resolve_session(session, agent_id) else {
            return none;
        };
        let route_key = session
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .or_else(|| agent_id.map(str::to_owned));
        let result = match signal {
            ModelOutputSignal::Content {
                kind,
                message_key,
                delta,
            } => self.check_content(&session_id, message_key, *kind, delta),
            ModelOutputSignal::ToolCall { name, input } => {
                self.check_tool_call(&session_id, name, input)
            }
        };
        if !result.detected {
            return none;
        }
        // compact 压缩轮命中：直接终止本次模型请求，不进入恢复/重试流程。
        if route_key
            .as_deref()
            .and_then(|key| self.request_source(key))
            .is_some_and(|source| source == COMPACT_QUERY_SOURCE)
        {
            let loop_type = result
                .r#type
                .unwrap_or(LoopType::ChantingIdenticalSentences);
            self.mark_terminated(&session_id);
            return ModelOutputOutcome {
                action: LoopRecoveryAction::Abort {
                    level: LoopLevel::Warning,
                    loop_type,
                },
                signal: self.loop_detected_signal(&session_id, &result),
            };
        }
        let action = self.recover(&session_id, &result);
        let LoopRecoveryAction::Abort { level, loop_type } = action else {
            return ModelOutputOutcome {
                action,
                signal: None,
            };
        };
        // 反馈文案随中止暂存，下一轮 `BeforeTurnStart` 注入会话。
        let detail = match level {
            LoopLevel::Warning => None,
            LoopLevel::Error => result.detail.as_deref(),
        };
        let text = feedback::feedback_text(level, loop_type, detail);
        self.stash_feedback(&session_id, text);
        // 允许宿主重试本轮的登记在这一轮结算后仍保留，续推询问据此决定是否重试。
        self.store.with_entry(
            &session_id,
            &self.config,
            &self.tool_config,
            now_ms(),
            |entry| entry.request_retry(),
        );
        ModelOutputOutcome {
            action,
            signal: self.loop_detected_signal(&session_id, &result),
        }
    }

    fn should_retry(&self, session_id: &SessionId) -> bool {
        // 业务侧的重试上限：本轮登记了许可、且累计命中次数没超过 L1/L2 两次。
        self.store.with_entry(
            session_id,
            &self.config,
            &self.tool_config,
            now_ms(),
            |entry| {
                entry.retry_pending
                    && entry.content.retry_count() <= MAX_LOOP_RETRIES
                    && entry.tool.retry_count() <= MAX_LOOP_RETRIES
            },
        )
    }

    fn terminate_recovery(&self, session_id: &SessionId) {
        self.mark_terminated(session_id);
    }

    fn pending_tool_results(
        &self,
        _session_id: &SessionId,
        messages: &[context_management_contracts::session::Message],
    ) -> Vec<context_management_contracts::session::Message> {
        use context_management_contracts::session::{
            ConversationMessageExt, MessageBlock, MessageHead, MessageHeadExt,
        };

        let mut answered = std::collections::HashSet::new();
        for message in messages {
            for block in message.blocks() {
                if let MessageBlock::ToolResult { tool_use_id, .. } = block {
                    answered.insert(tool_use_id.clone());
                }
            }
        }
        let mut results = Vec::new();
        for message in messages {
            for block in message.blocks() {
                let MessageBlock::ToolUse { id, .. } = block else {
                    continue;
                };
                if answered.contains(id) {
                    continue;
                }
                let mut body = ConversationMessage::new(vec![MessageBlock::ToolResult {
                    tool_use_id: id.clone(),
                    content: serde_json::Value::String(SKIPPED_TOOL_RESULT_TEXT.to_owned()),
                    is_error: true,
                }]);
                body.head = MessageHead::new();
                results.push(context_management_contracts::session::Message::Tool(body));
            }
        }
        results
    }
}

/// 当前时间（Unix 纪元毫秒）。时钟退化到纪元前时按 0 处理。
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0_u64)
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_loopdetect/tests.rs"]
mod tests;
