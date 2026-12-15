//! `context-persist` 插件：把超阈值的工具结果落盘为会话媒体文件，消息历史只留预览。
//!
//! 设计稿 `sr.tool-persist.*`（大结果落盘 / 每消息预算 / 目录容量控制 / 恢复重建）的落地实现。
//! 对外形态是**事件订阅**：tools 编排与 MCP 不直调本组件，落盘结果经回执返回给调用方。
//!
//! # 已接线
//!
//! - **入口**：订阅 `agent-runtime/loop-lifecycle` 的 `AfterTurnEnd`（工具结果已追加到会话）与
//!   `PostToolUse`（尽力而为的先手），两者都调用同一份**幂等**的会话视图扫描：视图是结果内容的
//!   权威来源，不依赖 hook 载荷的形状。解析/落盘失败只记 warn，不阻塞工具执行。
//! - **写回**：落盘后用 `SessionApi::replace_message` 把**持久化**的 `<persisted-output>` 预览消息
//!   写回视图，消息历史只留预览与路径，重放得到同一份预览。
//! - **落盘**：经 `SessionMediaService` 的 `to_media` 写入 `MediaType::Plain` +
//!   子类型 `tool-result`，返回的 `MediaPath`（`//<sid>/plain/<id>`）作为回执路径。
//! - **阈值**：`min(工具声明 maxResultSizeChars, 10_000)`，声明 Infinity 豁免。
//! - **预览**：2000 UTF-16 code units，`lastNewline > 0.5 × max` 时按换行边界截断，否则直切。
//! - **容量控制**：向 `SessionMediaService` 注册
//!   `MediaSpaceControl { Plain, Some("tool-result"), max_bytes: Some(1 GiB) }`；清理动作由媒体
//!   服务的空间策略承担，本组件只在清理前后测量总量（薄封装，
//!   [`context_management_contracts::context::context_persist::EnforceMaxTotalSizeResult`]）。
//! - **替换状态**：按会话维护 [`ContentReplacementState`]，`mustReapply` 从内存 Map 零 I/O 重放
//!   字节一致的替换，保跨轮 prompt 缓存稳定。
//! - **每消息预算**：预算上限、消息分组、三分区（mustReapply → frozen → fresh）为纯函数；
//!   [`ContextPersist::enforce_message_budget`] 是批量路径的接线点。
//!
//! # 遥测
//!
//! 本仓没有 observability 事件总线端口（`observability.emit` 未接线），埋点实现是 `tracing`
//! 结构化事件，事件名沿用设计稿的完整点号名称：
//!
//! | 设计事件 | 级别 | 触发点 |
//! |---|---|---|
//! | `tool_result.storage.persist.started` | debug | 预处理通过、开始落盘 |
//! | `tool_result.storage.persist.completed` | info | 媒体写入成功、预览与状态更新完成 |
//! | `tool_result.storage.persist.failed` | warn | 序列化 / 目录 / 写文件失败或媒体服务缺席 |
//! | `tool_result.budget.skipped` | debug | `image_block` / `below_threshold`（不含 Infinity 豁免） |
//! | `tool_result.budget.enforced` | info | 批量预算执行结束（含全部 fresh 失败） |
//! | `tool_result.storage.total_cap_enforced` | info | 媒体空间策略真的移除了文件 |
//! | `tool_result.storage.transcript.written` | info | 预览消息写回转录（`replace_message` 成功） |
//!
//! 全部属性只记长度、阈值、耗时、错误类别、工具名与哈希后的 ID/路径；正文、预览内容与
//! 本机绝对路径都不进日志。
//!
//! # 未接线（仅一处，契约能力缺失）
//!
//! - `TODO(context-persist): MediaError::Io 只携带折叠后的类别文本，拿不到原始 OS errno，`
//!   `errorKind / retryable 只能按文本启发式归因；契约给 MediaError 带上原始 errno 后按码判定。`
//! - 媒体服务缺席时按设计**降级**：只做诊断、原文照发，不视为缺陷。
//! - 同 `tool_use_id` 的重复事件由媒体服务的**内容哈希去重**收敛（同内容返回同一路径）；内容变化
//!   时新建文件，`mustReapply` 由内存替换状态保证字节稳定。

pub mod budget;
pub mod media;
pub mod persist;
pub mod preview;
pub mod recovery;
pub mod state;
pub mod turn;

pub use budget::{
    BudgetCandidate, BudgetEnforcementStats, BudgetMessage, BudgetPlan,
    DEFAULT_MAX_RESULT_SIZE_CHARS, GroupPartition, GroupPlan, MAX_PER_MESSAGE_BUDGET_CHARS,
    MAX_TOOL_RESULTS_PER_MESSAGE_CHARS, MIN_PER_MESSAGE_BUDGET_CHARS, MessageGroup, MessageRole,
    ModelWindow, collect_candidates_by_message, get_per_message_budget_limit, partition_group,
    plan_message_budget, summarize_plan,
};
pub use media::{
    TOOL_RESULT_MEDIA_MAX_BYTES, TOOL_RESULT_MEDIA_SUBTYPE, classify_media_error,
    errno_from_io_message, error_message_for_errno, list_tool_results, register_capacity_control,
    retryable_for_errno, store_tool_result, tool_result_space_control,
};
pub use persist::{
    ContextPersist, HookPayloadError, PERSISTED_OUTPUT_PREFIX, Preprocessed,
    ToolResultPersistRequest, build_persisted_output, get_persistence_threshold,
    is_persistence_exempt, no_output_message, preprocess_tool_result,
};
pub use preview::{
    PREVIEW_SIZE, Preview, generate_preview, generate_preview_with_limit, utf16_len,
};
pub use state::{CLEARED_MESSAGE_SENTINEL, ContentReplacementState};
pub use turn::{ToolResultCandidate, TurnPersistSummary};

/// 本组件的日志 target（业务实现与 Cordis 适配器共用）。
pub(crate) const LOG_TARGET: &str = "codeagent_context_persist";

/// 单结果落盘阈值：工具没声明更小上限时，超过 10_000 字符才落盘。
pub const PERSISTENCE_THRESHOLD: usize = 10_000_usize;
