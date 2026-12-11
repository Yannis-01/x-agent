//! context-loopdetect 的业务 trait 接口。

use crate::SessionId;
use crate::context::context_loopdetect::{
    ContentDeltaKind, LoopDetectedSignal, LoopDetectionResult, LoopDetectorConfig, LoopLevel,
    LoopRecoveryAction, LoopTurnOutcome, LoopType, ModelOutputOutcome, ModelOutputSignal,
    SessionLoopState,
};

/// context-loopdetect 的业务接口，产出复读检测结果与纠偏反馈文案。
///
/// 检测是纯内存计算（无 IO），因此接口保持同步：调用方就是事件订阅方，不需要异步桥接。
/// 接口只产出结果与文案；纠偏消息注入会话、`loop.detected` 映射 SSE 都由 session / query
/// 服务层承担，见实现 crate 的 TODO 清单。
pub trait ContextLoopdetectApi: Send + Sync {
    /// 当前生效的内容复读检测配置。
    fn config(&self) -> LoopDetectorConfig;

    /// 追加一段模型流式输出并做内容复读检测。
    ///
    /// 流式历史按 `session_id + message_id` 累积：text 与 thinking 两个通道共享同一份历史
    /// （与设计一致，`kind` 只用于区分来源）；`message_id` 变化视为新的一段流式输出，
    /// 历史与命中缓存清空，重试计数与放养标志保留。
    /// # 参数
    /// - `session_id`：目标会话。
    /// - `message_id`：助手消息标识（模型回复事件里的 `message_id`）。
    /// - `kind`：增量通道（text / thinking）。
    /// - `delta`：本次增量文本；为空时不做检测。
    /// # 返回值
    /// 命中返回带类型、详情与计数的结果；未命中、已检出（幂等返回缓存）、
    /// `skipDetection` 置位或总开关关闭时返回 [`LoopDetectionResult::none`]。
    fn check_content(
        &self,
        session_id: &SessionId,
        message_id: &str,
        kind: ContentDeltaKind,
        delta: &str,
    ) -> LoopDetectionResult;

    /// 记录一次工具调用并做工具复读检测。
    ///
    /// key 为 `{name}:{JSON.stringify(input)}`，按 FNV-1a 32 位 hash 入史；窗口内相同调用次数、
    /// 以及窗口内该 key 的相邻间隔共同决定是否命中。
    /// # 参数
    /// - `session_id`：目标会话。
    /// - `tool_name`：工具名。
    /// - `input`：工具入参（JSON 对象）。
    /// # 返回值
    /// 命中返回 `consecutive_identical_tool_calls`；未命中、已检出、放养或关闭时返回未检测到。
    fn check_tool_call(
        &self,
        session_id: &SessionId,
        tool_name: &str,
        input: &serde_json::Value,
    ) -> LoopDetectionResult;

    /// 构造某级别、某类型的纠偏反馈文案（4 段硬编码 system-reminder 之一）。
    ///
    /// L1 不注入 `detail`，L2 把 `detail`（复读对象）拼进文案；`detail` 为空时按空串注入。
    fn feedback_text(&self, level: LoopLevel, loop_type: LoopType, detail: Option<&str>) -> String;

    /// 展示层文案：首次命中与再次命中分别对应设计里的两句话。
    fn loop_detected_message(&self, repeated: bool) -> &'static str;

    /// 由检测结果构造 `loop.detected` 信号载荷（级别与重试次数取自会话状态）。
    fn loop_detected_signal(
        &self,
        session_id: &SessionId,
        result: &LoopDetectionResult,
    ) -> Option<LoopDetectedSignal>;

    /// 设置放养标志：置位后该会话的后续检测全部短路，`reset` 不清除。
    fn set_skip_detection(&self, session_id: &SessionId, skip: bool);

    /// 清理本轮的检测中间态（流式历史、触发计数、命中缓存），保留重试次数与放养标志。
    ///
    /// 工具复读的滑动窗口跨轮保留：慢速轮询的正确性依赖窗口内跨轮累计的调用序列。
    fn reset(&self, session_id: &SessionId);

    /// 记录一轮的检测结果，驱动重试计数自愈。
    ///
    /// 工具复读：连续 `self_heal_turns` 轮非工具复读后把工具重试计数清零。
    /// 内容复读：未触发内容复读的轮次成功后把内容重试计数清零。
    fn record_turn(&self, session_id: &SessionId, tool_loop_turn: bool, content_loop_turn: bool);

    /// 读取会话检测状态快照；未知会话返回默认值（全部为 0 / false）。
    fn session_state(&self, session_id: &SessionId) -> SessionLoopState;

    /// 命中后的恢复决策：按命中类型累加重试计数，超过 L2 后置放养，并登记"本轮由本插件
    /// 中止"，供轮次结束时消费。
    ///
    /// 放养（`skipDetection`）后仍返回 [`LoopRecoveryAction::Continue`]，由检测入口短路。
    /// # 参数
    /// - `session_id`：目标会话。
    /// - `result`：检测结果；`detected` 为假时返回 `Continue`。
    /// # 返回值
    /// `Abort { level, loop_type }` 时调用方应注入纠偏反馈并通过 hook 错误中止本轮。
    fn recover(&self, session_id: &SessionId, result: &LoopDetectionResult) -> LoopRecoveryAction;

    /// 轮次结束：消费"本轮由本插件中止"的登记，并驱动自愈计数。
    ///
    /// 上一轮由本插件中止时按命中类型记一轮复读（不清零）；否则记一轮非复读，内容重试计数
    /// 清零、工具复读连续 `self_heal_turns` 轮非复读后清零。
    fn on_turn_end(&self, session_id: &SessionId) -> LoopTurnOutcome;

    /// 新一轮用户输入：清理本轮检测中间态（流式历史、命中缓存），保留重试次数与放养标志。
    fn on_loop_start(&self, session_id: &SessionId);

    /// 模型输出信号：先按 Agent 归属到会话，再做内容/工具复读检测。
    ///
    /// 命中时暂存纠偏反馈（下一轮注入）并返回 [`LoopRecoveryAction::Abort`]，调用方据此以
    /// 模型请求 hook 的错误结束本次请求；Agent 未登记或已放养时返回 `Continue`。
    /// # 参数
    /// - `session_id`：模型请求所属会话；分片 hook 载荷里的 `session_id`，为空时按 Agent 归因。
    /// - `agent_id`：模型请求的 Agent 标识；分片 hook 载荷里的 `agent_id`。
    /// - `signal`：归一后的输出信号。
    /// # 返回值
    /// `action` 为中止决策；`signal` 在命中且中止时携带 `loop.detected` 载荷，由调用方发布。
    fn on_model_output(
        &self,
        session_id: Option<&str>,
        agent_id: Option<&str>,
        signal: &ModelOutputSignal,
    ) -> ModelOutputOutcome;

    /// 本轮中止后是否允许宿主重试该轮。
    ///
    /// 命中中止后置位，下一轮开始或放养/终止时清除；宿主在续推询问里据此决定是否重试。
    fn should_retry(&self, session_id: &SessionId) -> bool;

    /// 终止本轮恢复流程（compact 来源命中、或 idle 超时与复读同时命中时调用）。
    fn terminate_recovery(&self, session_id: &SessionId);

    /// 为未执行的工具调用补齐合成 tool_result（`needsFollowUp`）。
    ///
    /// 中止轮可能已经写入带 `tool_use` 的助手消息而没有对应结果；下一次请求要求配对，
    /// 这里按缺失的 `tool_use_id` 追加 `[Loop detected — tool execution skipped]` 结果。
    fn pending_tool_results(
        &self,
        session_id: &SessionId,
        messages: &[crate::session::Message],
    ) -> Vec<crate::session::Message>;
}
