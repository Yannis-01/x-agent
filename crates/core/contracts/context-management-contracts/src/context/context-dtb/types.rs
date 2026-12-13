//! context-dtb 的数据结构与错误类型。
//!
//! 类型口径来自设计稿「动态工具预算注入 - sr.session-dtb.budget-guidance」：配置是四级合并后的
//! 生效值（settings.json → 本地 .cac.json → 云端 `/function/query` → 默认值，逐字段覆盖），
//! 轮次状态按 conversationId 隔离，checkpoint 是 `record_response_turn` 按优先级唯一命中的阶段。

use serde::{Deserialize, Serialize};

/// 默认初始预算（首窗口工具调用轮次上限，面向 `budget-config.ts` 的 `initialBudget: 25`）。
pub const DEFAULT_INITIAL_BUDGET: u32 = 25_u32;

/// 默认追加预算（首窗口耗尽后激活的储备轮次，面向 `budget-config.ts` 的 `additionalBudget: 100`）。
pub const DEFAULT_ADDITIONAL_BUDGET: u32 = 100_u32;

/// 动态工具预算配置（四级合并后的生效值）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DynamicTurnConfig {
    /// 初始预算（工具调用轮次上限）。
    pub initial_budget: u32,
    /// 追加预算（超出初始预算后的额外轮次）。
    pub additional_budget: u32,
    /// 是否启用动态工具预算。
    pub enabled: bool,
}

impl Default for DynamicTurnConfig {
    /// 默认值与源码一致（`budget-config.ts:26-30`）：DTB 默认关闭，`initialBudget = 25`，
    /// `additionalBudget = 100`。
    fn default() -> Self {
        Self {
            initial_budget: DEFAULT_INITIAL_BUDGET,
            additional_budget: DEFAULT_ADDITIONAL_BUDGET,
            enabled: false,
        }
    }
}

/// 单个对话（conversationId）的轮次状态（TurnTracker 内部状态，按 conversationId 隔离）。
///
/// 预算窗口不额外落字段：首窗口是否耗尽由 `tool_turns > initial_budget` 直接判定，因此
/// `ConversationTurnState` 只需要累计计数与最近提醒标记。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationTurnState {
    /// 工具调用轮次计数（`PostToolUse` 经 wave batching 后每个波次 +1）。
    pub tool_turns: u32,
    /// 对话轮次计数（用户提问 / 子代理启动各 +1）。
    pub conversation_turns: u32,
    /// 最近一次阶段提醒的 checkpoint 编号（诊断用途，不参与阈值判定）。
    pub last_reminder_phase: u32,
}

/// 预算 checkpoint（`TurnTracker::record_response_turn` 的返回值）。
///
/// 阈值表按优先级唯一命中，见设计稿「阶段阈值表」（`turn-tracker.ts:76-216`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointPhase {
    /// 首窗口耗尽：激活储备（`currentBudget = initial + additional`）。
    ReserveStart,
    /// 名义预算恰好用尽（`turnsOver === 0`）。
    Exhausted,
    /// 超预算周期提醒（`turnsOver % max(20, ceil(additional × 0.2)) === 0`）。
    OverBudget,
    /// 首窗口仅剩 1 轮（`remaining === 1`）。
    PreExtension,
    /// 储备临界（`remaining === min(5, max(1, ceil(additional × 0.05)))`）。
    ReserveCritical,
    /// 储备低位（`remaining === max(2, ceil(additional × 0.2))`）。
    ReserveLow,
    /// 储备中点（`remaining === max(1, ceil(additional × 0.5))`）。
    ReserveMid,
    /// 首窗口低位（`remaining === max(2, ceil(initial × 0.2))`）。
    Low,
    /// 首窗口中点（`turnsUsed === max(1, ceil(initial × 0.5))`）。
    Midpoint,
}

impl CheckpointPhase {
    /// 全部 checkpoint，按阈值判定优先级排列（也是文档表格顺序）。
    pub const ALL: [Self; 9] = [
        Self::ReserveStart,
        Self::Exhausted,
        Self::OverBudget,
        Self::PreExtension,
        Self::ReserveCritical,
        Self::ReserveLow,
        Self::ReserveMid,
        Self::Low,
        Self::Midpoint,
    ];

    /// checkpoint 名称（与设计稿阈值表的 `checkpoint` 列一致）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReserveStart => "reserve_start",
            Self::Exhausted => "exhausted",
            Self::OverBudget => "over_budget",
            Self::PreExtension => "pre_extension",
            Self::ReserveCritical => "reserve_critical",
            Self::ReserveLow => "reserve_low",
            Self::ReserveMid => "reserve_mid",
            Self::Low => "low",
            Self::Midpoint => "midpoint",
        }
    }

    /// checkpoint 编号（1 起），用于 [`ConversationTurnState::last_reminder_phase`] 的诊断记录。
    pub fn code(self) -> u32 {
        match self {
            Self::ReserveStart => 1_u32,
            Self::Exhausted => 2_u32,
            Self::OverBudget => 3_u32,
            Self::PreExtension => 4_u32,
            Self::ReserveCritical => 5_u32,
            Self::ReserveLow => 6_u32,
            Self::ReserveMid => 7_u32,
            Self::Low => 8_u32,
            Self::Midpoint => 9_u32,
        }
    }

    /// 是否发 `dtb.checkpoint` 埋点：设计稿 `NO_LOG_CHECKPOINTS = {pre_extension, reserve_critical}`
    /// 不打点，其余 checkpoint 都打点。
    pub fn logs_telemetry(self) -> bool {
        !matches!(self, Self::PreExtension | Self::ReserveCritical)
    }

    /// `dtb.checkpoint` 载荷里的 `phase` 粗分类（设计稿枚举：`normal | extension | exhausted |
    /// over_budget`）：储备阶段的 checkpoint 归入 `extension`，首窗口内的归入 `normal`。
    pub fn telemetry_phase(self) -> &'static str {
        match self {
            Self::Exhausted => "exhausted",
            Self::OverBudget => "over_budget",
            Self::ReserveStart | Self::ReserveCritical | Self::ReserveLow | Self::ReserveMid => {
                "extension"
            }
            Self::PreExtension | Self::Low | Self::Midpoint => "normal",
        }
    }
}

/// context-dtb 遥测载荷（设计稿 `dtb.session_start` / `dtb.checkpoint`）。
///
/// 字段口径：`dtb.session_start` 携带 `{conversationId, toolTurns, conversationTurns, budget}`；
/// `dtb.checkpoint` 携带 `{conversationId, toolTurns, conversationTurns, phase}`。两个事件共用一个
/// 载体，按 [`DtbTelemetry::event`] 取值区分，未使用的字段为 `None`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DtbTelemetry {
    /// 事件名：`dtb.session_start` / `dtb.checkpoint`。
    pub event: &'static str,
    /// 轮次状态所属的 conversationId（子代理为 `agent_id`）。
    pub conversation_id: String,
    /// 该对话的工具调用轮次计数。
    pub tool_turns: u32,
    /// 该对话的对话轮次计数。
    pub conversation_turns: u32,
    /// `dtb.session_start` 的当前预算（首窗口或已激活储备）；`dtb.checkpoint` 为 `None`。
    pub budget: Option<u32>,
    /// `dtb.checkpoint` 的阶段粗分类；`dtb.session_start` 为 `None`。
    pub phase: Option<&'static str>,
}

impl DtbTelemetry {
    /// `dtb.session_start`：会话启动预算声明。
    pub fn session_start(
        conversation_id: impl Into<String>,
        tool_turns: u32,
        conversation_turns: u32,
        budget: u32,
    ) -> Self {
        Self {
            event: "dtb.session_start",
            conversation_id: conversation_id.into(),
            tool_turns,
            conversation_turns,
            budget: Some(budget),
            phase: None,
        }
    }

    /// `dtb.checkpoint`：预算阶段化提醒。
    pub fn checkpoint(
        conversation_id: impl Into<String>,
        tool_turns: u32,
        conversation_turns: u32,
        phase: CheckpointPhase,
    ) -> Self {
        Self {
            event: "dtb.checkpoint",
            conversation_id: conversation_id.into(),
            tool_turns,
            conversation_turns,
            budget: None,
            phase: Some(phase.telemetry_phase()),
        }
    }
}
