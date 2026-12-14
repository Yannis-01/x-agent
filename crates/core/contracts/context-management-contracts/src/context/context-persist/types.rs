//! context-persist 的数据结构与错误类型。
//!
//! 这里只声明跨单元可见的 DTO 与回执形状；落盘、预览、替换状态与预算等实现在
//! `codeagent-plugin-session-management` 的 `context_persist` 组件。

use crate::ToolCallId;
use serde::{Deserialize, Serialize};

/// 转录中的替换显式记录（重建替换状态依据，不解析预览/占位文本）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentReplacementRecord {
    /// 记录种类。
    pub kind: String,
    /// 被替换的工具调用 ID。
    pub tool_use_id: ToolCallId,
    /// 替换内容（`<persisted-output>` 预览块）。
    pub replacement: String,
}

/// 工具结果落盘成功回执。
///
/// 消息历史只保留 [`PersistedToolResult::preview`] 与路径，原始正文不再进上下文。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedToolResult {
    /// 落盘文件的引用路径（承载会话媒体 URI，见实现侧说明）。
    pub filepath: String,
    /// 原始大小（字节）。
    pub original_size: usize,
    /// 原始正文是否为 JSON。
    pub is_json: bool,
    /// 预览内容（前 2000 字符，尽量在换行边界处截断）。
    pub preview: String,
    /// 预览是否被截断（原始正文比预览长）。
    pub has_more: bool,
}

/// 工具结果落盘失败回执。
///
/// 调用方（tools 编排 / MCP）拿到 `Err` 时一律降级保留原文，不替换为预览/占位。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PersistToolResultError {
    /// 失败阶段（`serialize` / `mkdir` / `write_file`）。
    pub failure_stage: &'static str,
    /// 文件系统错误码（ENOENT / EACCES / ENOSPC / EROFS / EMFILE / EEXIST 等）。
    pub errno: Option<String>,
    /// `ENOSPC` / `EMFILE` / `EROFS` 时为 false（立即重试不可恢复），其余 true。
    pub retryable: bool,
}

/// 落盘来源路径（目录总量控制的触发来源）。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistSource {
    /// 单结果落盘（大结果超过阈值）。
    SingleResult,
    /// 每消息预算（批量）。
    MessageBudget,
    /// shell 直写。
    DirectPersist,
}

/// 落盘请求的来源入口（设计稿 payload 的 `origin` 字段）。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistOrigin {
    /// tools 编排的结果映射阶段。
    Orchestration,
    /// MCP 调用路径。
    Mcp,
}

/// 单结果不落盘的原因。
///
/// 设计稿的 `tool_result.budget.skipped` 只登记 `image_block` / `below_threshold`；
/// `exempted`（工具声明 Infinity）不发该遥测，只记录诊断日志。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistSkipReason {
    /// 结果含 image 块，不可落盘。
    ImageBlock,
    /// 正文长度未超过落盘阈值。
    BelowThreshold,
    /// 工具声明 `maxResultSizeChars = Infinity`，豁免落盘。
    Exempted,
}

/// 单结果落盘处理链的结果。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub enum PersistenceOutcome {
    /// 已落盘并生成预览替换块。
    Persisted(PersistedToolResult),
    /// 按规则跳过（不落盘，调用方原样保留）。
    Skipped {
        /// 跳过原因。
        reason: PersistSkipReason,
    },
    /// 落盘失败，调用方降级保留原文。
    Failed(PersistToolResultError),
}

/// 落盘目录容量控制的执行结果。
///
/// 设计稿对应 `enforce_max_total_size` 的 `Ok(Some(..))` 分支；`Ok(None)` 表示未超限、
/// 目录不存在或没有结果文件（"无文件可删"是正常态，不是错误）。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct EnforceMaxTotalSizeResult {
    /// 被移除的文件数。
    pub files_touched: u32,
    /// 清理前总量（媒体索引只提供字节数，字段名沿用设计稿的 chars）。
    pub chars_before: u64,
    /// 清理后总量（媒体索引只提供字节数，字段名沿用设计稿的 chars）。
    pub chars_after: u64,
    /// 本次容量控制耗时（ms）。
    pub duration_ms: u64,
}

impl EnforceMaxTotalSizeResult {
    /// 按设计稿字段顺序构造结果。
    pub fn new(files_touched: u32, chars_before: u64, chars_after: u64, duration_ms: u64) -> Self {
        Self {
            files_touched,
            chars_before,
            chars_after,
            duration_ms,
        }
    }

    /// 本次清理释放的总量。
    pub fn freed(&self) -> u64 {
        self.chars_before.saturating_sub(self.chars_after)
    }

    /// 是否真的移除了文件；没有移除时调用方不必发 `total_cap_enforced` 遥测。
    pub fn is_noop(&self) -> bool {
        self.files_touched == 0_u32
    }
}
