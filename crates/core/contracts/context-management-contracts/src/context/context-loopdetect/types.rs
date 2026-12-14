//! context-loopdetect 的数据结构：复读类型、检测结果、检测配置与会话状态快照。
//!
//! 口径来源：设计 `### context-loopdetect 插件`、
//! `sr.session-loopdetect.streaming-chanting`、`sr.session-loopdetect.tool-call-repeat`。
//! 本模块只声明跨插件可见的类型，检测算法与状态机属于实现 crate。

use serde::{Deserialize, Serialize};

use crate::SessionId;

/// 复读检测类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopType {
    /// 内容复读：模型反复输出相同句子（chanting）。
    ChantingIdenticalSentences,
    /// 工具复读：模型反复发起参数完全相同的工具调用。
    ConsecutiveIdenticalToolCalls,
}

impl LoopType {
    /// 稳定的小写下划线名字，用于遥测字段与对外信号，避免依赖 serde 的序列化细节。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ChantingIdenticalSentences => "chanting_identical_sentences",
            Self::ConsecutiveIdenticalToolCalls => "consecutive_identical_tool_calls",
        }
    }
}

/// 复读级别：首次命中为警告，再次命中升级为错误。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopLevel {
    /// 第一层命中（L1）：提示模型换策略。
    Warning,
    /// 第二层命中（L2）：升级为纠偏，反馈文案注入复读对象。
    Error,
}

impl LoopLevel {
    /// 稳定的小写名字，`loop.detected` 信号的 `level` 字段取值。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

/// 复读检测结果。未命中时只有 `detected = false`，其余字段缺省。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopDetectionResult {
    /// 是否命中复读。
    pub detected: bool,
    /// 命中的复读类型；未命中为空。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#type: Option<LoopType>,
    /// 命中详情：重复出现的对象摘要（内容复读为重复子串，工具复读为重复调用），
    /// 未命中为空。实现按字符截断，不让整段输出进入载荷。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// 命中计数：内容复读为重复子串在链上的出现次数，工具复读为窗口内相同调用的次数。
    pub count: u32,
}

impl LoopDetectionResult {
    /// 未检测到复读。
    pub fn none() -> Self {
        Self {
            detected: false,
            r#type: None,
            detail: None,
            count: 0_u32,
        }
    }

    /// 命中的检测结果。
    pub fn hit(loop_type: LoopType, detail: impl Into<String>, count: u32) -> Self {
        Self {
            detected: true,
            r#type: Some(loop_type),
            detail: Some(detail.into()),
            count,
        }
    }
}

/// 模型流式增量的通道。text 与 thinking 两个通道都进入内容复读检测（同一份流式历史）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentDeltaKind {
    /// 正文增量。
    Text,
    /// 思考增量。
    Thinking,
}

impl ContentDeltaKind {
    /// 稳定的小写名字，便于调试与遥测。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Thinking => "thinking",
        }
    }
}

/// 单层 SAM（后缀自动机）检测参数。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SamLayerConfig {
    /// 候选子串的最小字符数。
    pub min_len: usize,
    /// 候选子串的最小出现次数。
    pub min_occ: usize,
    /// 扫描窗口字符数；`None` 表示全文。
    pub window_chars: Option<usize>,
    /// 触发所需的最小得分（得分 = 子串字符数 × 链上出现次数）。
    pub min_score: u64,
    /// 同一链内相邻两次出现之间允许的最大间隔（字符数，不计两次出现的自身长度）。
    pub max_gap: usize,
    /// 跳过误报过滤：稀疏层对超长子串不做过表层过滤。
    pub skip_filters: bool,
}

/// 密集层（第一层）默认参数：40 / 20 / 窗口 5000 / 3000 / gap 40 / 不计重叠。
pub const SAM_MIN_LEN: usize = 40_usize;
/// 密集层默认最小出现次数。
pub const SAM_MIN_OCC: usize = 20_usize;
/// 密集层默认窗口字符数。
pub const SAM_WINDOW_CHARS: usize = 5_000_usize;
/// 密集层默认最小得分。
pub const SAM_MIN_SCORE: u64 = 3_000_u64;
/// 密集层默认最大链间隔。
pub const SAM_MAX_GAP: usize = 40_usize;

/// 稀疏层（第二层）默认参数：1000 / 12 / 全文 / 10000 / gap 500 / skipFilters。
pub const SAM_SPARSE_MIN_LEN: usize = 1_000_usize;
/// 稀疏层默认最小出现次数。
pub const SAM_SPARSE_MIN_OCC: usize = 12_usize;
/// 稀疏层默认最小得分。
pub const SAM_SPARSE_MIN_SCORE: u64 = 10_000_u64;
/// 稀疏层默认最大链间隔。
pub const SAM_SPARSE_MAX_GAP: usize = 500_usize;

/// 流式历史尾部上限（字符）：防止 O(n²) 的 SAM 重建分配。
pub const STREAM_HISTORY_MAX_CHARS: usize = 50_000_usize;
/// 定时器触发间隔（毫秒）：距上次密集检测超过它，下一个增量也触发一次密集检测。
pub const TIMER_TRIGGER_MS: u64 = 1_000_u64;
/// 密集层字符触发阈值：累计达到它触发第一层密集检测。
pub const DENSE_TRIGGER_CHARS: usize = 500_usize;
/// 稀疏层字符触发阈值：累计达到它触发第二层稀疏检测。
pub const SPARSE_TRIGGER_CHARS: usize = 5_000_usize;
/// 归一化后长度下限：低于它直接返回未检测（避免在短文本上建 SAM）。
pub const MIN_NORMALIZED_CHARS: usize = 1_000_usize;

/// 误报过滤配置：四层过滤链的阈值。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FalsePositiveFilterConfig {
    /// 候选子串的最小显示宽度（CJK 计 2）。
    pub min_display_width: usize,
    /// 候选子串的最大显示宽度（CJK 计 2）。
    pub max_display_width: usize,
    /// 免检清单：命中任一子串的候选视为误报（正常重复的样板文本）。
    pub omit: Vec<String>,
}

/// 误报过滤默认最小显示宽度：与密集层最小长度同量级。
pub const FILTER_MIN_DISPLAY_WIDTH: usize = 40_usize;
/// 误报过滤默认最大显示宽度：与密集层窗口同量级。
pub const FILTER_MAX_DISPLAY_WIDTH: usize = 5_000_usize;
/// 免检清单默认值：正常场景中确实会重复出现的样板文本。
pub const DEFAULT_FILTER_OMIT: [&str; 3] = [
    "All rights reserved.",
    "Licensed under the Apache License",
    "Permission is hereby granted, free of charge",
];

impl Default for FalsePositiveFilterConfig {
    fn default() -> Self {
        Self {
            min_display_width: FILTER_MIN_DISPLAY_WIDTH,
            max_display_width: FILTER_MAX_DISPLAY_WIDTH,
            omit: DEFAULT_FILTER_OMIT
                .iter()
                .map(|entry| (*entry).to_owned())
                .collect(),
        }
    }
}

/// 内容复读检测配置。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoopDetectorConfig {
    /// 总开关；关闭时 `check_content` / `check_tool_call` 直接返回未检测到。
    pub enabled: bool,
    /// 流式历史尾部上限（字符）。
    pub stream_history_max_chars: usize,
    /// 定时器触发间隔（毫秒）。
    pub timer_trigger_ms: u64,
    /// 密集层字符触发阈值。
    pub dense_trigger_chars: usize,
    /// 稀疏层字符触发阈值。
    pub sparse_trigger_chars: usize,
    /// 归一化后长度下限。
    pub min_normalized_chars: usize,
    /// 密集层参数。
    pub dense: SamLayerConfig,
    /// 稀疏层参数。
    pub sparse: SamLayerConfig,
    /// 误报过滤参数。
    pub filter: FalsePositiveFilterConfig,
}

impl Default for LoopDetectorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            stream_history_max_chars: STREAM_HISTORY_MAX_CHARS,
            timer_trigger_ms: TIMER_TRIGGER_MS,
            dense_trigger_chars: DENSE_TRIGGER_CHARS,
            sparse_trigger_chars: SPARSE_TRIGGER_CHARS,
            min_normalized_chars: MIN_NORMALIZED_CHARS,
            dense: SamLayerConfig {
                min_len: SAM_MIN_LEN,
                min_occ: SAM_MIN_OCC,
                window_chars: Some(SAM_WINDOW_CHARS),
                min_score: SAM_MIN_SCORE,
                max_gap: SAM_MAX_GAP,
                skip_filters: false,
            },
            sparse: SamLayerConfig {
                min_len: SAM_SPARSE_MIN_LEN,
                min_occ: SAM_SPARSE_MIN_OCC,
                window_chars: None,
                min_score: SAM_SPARSE_MIN_SCORE,
                max_gap: SAM_SPARSE_MAX_GAP,
                skip_filters: true,
            },
            filter: FalsePositiveFilterConfig::default(),
        }
    }
}

/// 工具复读检测的滑动窗口大小。
pub const TOOL_CALL_WINDOW_SIZE: usize = 15_usize;
/// 工具复读检测的重复次数阈值：窗口内相同调用达到它触发。
pub const TOOL_CALL_REPEAT_THRESHOLD: usize = 10_usize;
/// 工具复读的整链间隔上限（毫秒，15 分钟）：任一相邻间隔达到它即整次否决。
pub const TOOL_CALL_REPEAT_MAX_INTERVAL_MS: u64 = 900_000_u64;
/// 自愈重置轮数：连续这么多轮非工具复读后把重试计数清零。
pub const TOOL_LOOP_SELF_HEAL_TURNS: u32 = 15_u32;

/// 工具复读检测配置。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCallLoopConfig {
    /// 总开关；关闭时 `check_tool_call` 直接返回未检测到。
    pub enabled: bool,
    /// 滑动窗口大小。
    pub window_size: usize,
    /// 重复次数阈值。
    pub repeat_threshold: usize,
    /// 整链间隔上限（毫秒）。
    pub max_interval_ms: u64,
    /// 自愈重置轮数。
    pub self_heal_turns: u32,
}

impl Default for ToolCallLoopConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            window_size: TOOL_CALL_WINDOW_SIZE,
            repeat_threshold: TOOL_CALL_REPEAT_THRESHOLD,
            max_interval_ms: TOOL_CALL_REPEAT_MAX_INTERVAL_MS,
            self_heal_turns: TOOL_LOOP_SELF_HEAL_TURNS,
        }
    }
}

/// 会话级复读检测状态快照（只读，供 query / session 层判断是否需要恢复动作）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionLoopState {
    /// 本轮是否已命中内容复读。
    pub content_detected: bool,
    /// 本轮是否已命中工具复读。
    pub tool_detected: bool,
    /// 内容复读累计重试次数（L1/L2 升级依据）。
    pub content_retry_count: u32,
    /// 工具复读累计重试次数（L1/L2 升级依据）。
    pub tool_retry_count: u32,
    /// 是否已进入放养模式：置位后后续检测全部短路，`reset` 不清除。
    pub skip_detection: bool,
    /// 连续非工具复读轮计数（自愈重置依据）。
    pub non_tool_loop_turns: u32,
}

/// `loop.detected` 信号的载荷。
///
/// 设计把它定义为对外 SSE 事件，由 session 服务层把本插件产出的检测结果映射发射；
/// 本插件只负责构造这份载荷，不直接写 SSE 通道。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopDetectedSignal {
    /// 会话标识。
    pub session_id: SessionId,
    /// 展示层文案（`"[Output detected loop, regenerating...]"` 或升级版）。
    pub message: String,
    /// 级别：首次 warning，再次 error。
    pub level: LoopLevel,
    /// 当前累计重试次数。
    pub retry_count: u32,
    /// 复读对象摘要；首次命中不注入、再次命中才带。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// 命中计数。
    pub count: u32,
}

/// 命中复读后的恢复决策。
///
/// 适配层把 [`LoopRecoveryAction::Abort`] 转成 hook 错误：hook 点支持取消与返回错误时，宿主
/// 中止本轮并重试；重试次数与放养标志由本插件维护。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopRecoveryAction {
    /// 未命中、已检出或已放养：继续本轮。
    Continue,
    /// 中止本轮：注入纠偏反馈后返回错误，宿主按 L1/L2 重试。
    Abort {
        /// 命中级别：首次 warning（L1），再次 error（L2）。
        level: LoopLevel,
        /// 命中的复读类型。
        loop_type: LoopType,
    },
}

impl LoopRecoveryAction {
    /// 是否要求中止本轮。
    pub fn is_abort(self) -> bool {
        matches!(self, Self::Abort { .. })
    }
}

/// 一轮结束后的自愈结果。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoopTurnOutcome {
    /// 上一轮是否由本插件中止（本轮是它的重试）。
    pub retried: bool,
    /// 本轮是否触发自愈清零。
    pub self_healed: bool,
    /// 当前内容复读重试次数。
    pub content_retry_count: u32,
    /// 当前工具复读重试次数。
    pub tool_retry_count: u32,
    /// 连续非工具复读轮计数。
    pub non_tool_loop_turns: u32,
    /// 是否已进入放养模式。
    pub skip_detection: bool,
}

/// 适配层归一后的模型输出信号。
///
/// `cac-llm` 的模型请求 hook 载荷按 Agent 归属；适配层把分片视图归一成这里的两种信号，
/// 业务层只依赖本类型，不直接依赖模型适配器契约。
#[derive(Clone, Debug, PartialEq)]
pub enum ModelOutputSignal {
    /// 可见文本或推理增量；`message_key` 标识本次回复，同一回复内累计、换回复即清空。
    Content {
        /// 增量通道：可见文本或推理。
        kind: ContentDeltaKind,
        /// 本次回复的稳定键（适配层按 Agent 与尝试序号拼装）。
        message_key: String,
        /// 本次增量内容。
        delta: String,
    },
    /// 已完成的工具调用块。
    ToolCall {
        /// 工具名。
        name: String,
        /// 工具入参。
        input: serde_json::Value,
    },
}

/// 模型输出信号的检测结果。
#[derive(Clone, Debug, PartialEq)]
pub struct ModelOutputOutcome {
    /// 恢复决策：命中且需要中止时给出 `Abort`。
    pub action: LoopRecoveryAction,
    /// 命中且中止时携带的 `loop.detected` 信号；未中止时为空。
    pub signal: Option<LoopDetectedSignal>,
}
