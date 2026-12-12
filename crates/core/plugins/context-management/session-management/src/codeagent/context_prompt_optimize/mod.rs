//! `context-prompt-optimize` 插件：把用户草稿提示词经小模型改写为更清晰的版本。
//!
//! - 输入：原始提示词 + 可选对话上下文；输出：改写后的文本或 `OptimizeError`。
//! - 斜杠命令前缀、占位符与 @ 引用都原样保留：前缀直接回拼，缺失的引用追加到结果尾部
//!   （AR-PO-02、AR-PO-03）。
//! - 输入分档决定小模型的输出预算，最终结果再按 `maxOutputChars` 计长，超限不截断、回传原输入
//!   （AR-PO-01、AR-PO-04）。
//!   提示词里的长度提示与输出预算是分档上限与 `maxOutputChars` 的较小值；首次超限时带更严格的
//!   约束重试一次，重试仍超限才回传原输入。
//! - 纯旁路：不读写会话状态与历史（AR-PO-05）；`enabled` 只读取、不生效（AR-PO-06）。
//!
//! 模型调用经模型目录 `LlmRuntime`（`codeagent.model.catalog`）的 `ModelRole::Small`；目录缺席时
//! 插件照常激活，优化返回可回退的 `Api` 错误。
//!
//! # 已接线
//!
//! - **端点**：`POST /api/v2/global/optimize-prompt`（`global.optimizePrompt`）由本插件的 Cordis
//!   适配器经 `HttpServerService` 注册。设计稿只登记 v2，`core-openapi` 的 v1 没有该路由，因此
//!   **不注册 v1**（挂 v1 需要设计稿与契约补登，不能由实现单方面新增）。
//! - **配置**：`settings.promptOptimizer`（`enabled` / `timeoutMs` / `maxOutputChars`）经配置服务
//!   下发：`ConfigSchemaRegistry` 注册字段，`SettingsProvider` 每次优化时读取工作区视图，层顺序
//!   `User → Additional → Project → Local → Flag`（后者覆盖前者）；缺失/类型不符/读取失败一律回退
//!   默认值，不阻断优化。`enabled` 只读取、不检查其值（AR-PO-06）。
//! - **模型调用**：改写调用在 `RequestOverrides` 的调用作用域里关闭模型思考，只影响这一次调用；
//!   模型不支持关闭思考时依次退到最低推理强度、不做控制。
//! - **遥测**：本仓当前的埋点实现是 **tracing 结构化事件**，事件名与设计稿的
//!   `prompt_optimize_*` 一致；observability.emit 服务接线后同一份属性改走 emit，事件名不变。
//!
//! # 设计事件名 → tracing 事件名
//!
//! | 设计事件名（AR-PO-07） | tracing 事件名 | 级别 | 关键属性 |
//! |---|---|---|---|
//! | `prompt_optimize_started` | `prompt_optimize_started` | info | `input_chars`、`max_output_length`（档位）、`output_limit`（提示与预算用的上限）、`max_output_chars`、`timeout_ms`、`enabled`（只读）、`has_context`、`slash_prefix` |
//! | `prompt_optimize_succeeded` | `prompt_optimize_succeeded` | info | `input_chars`、`output_chars`、`max_output_length`、`retried`、`elapsed_ms`、`restored_refs`、`slash_prefix` |
//! | `prompt_optimize_failed` | `prompt_optimize_failed` | warn / error | `reason`、`category`、`model_id`、`input_chars`、`output_chars`（超限时）、`elapsed_ms` |
//!
//! `failed` 的级别按 `ErrorCategory` 区分：超时/限流/不可用等瞬态失败记 warn，其余记 error；
//! 设计稿的 `reason ∈ api_error / empty_response / length_exceeded / timeout / exception` 中，
//! `exception` 没有对应分支（失败路径都已分类）。
//!
//! `prompt_optimize_retrying`（warn）不属于设计事件：首次改写超限、准备重试时记录
//! `input_chars`、`output_chars`、`max_output_chars`。
//!
//! 辅助日志（不属于设计事件）：空输入、纯斜杠命令透传、模型目录/模型不可用、配置回退都记 debug；
//! 全部只记长度、档位、耗时、reason、model id，绝不记提示词原文、模型回复原文或文件内容。

pub mod config;

#[allow(clippy::module_inception, reason = "插件模块与所属子域同名")]
mod context_prompt_optimize;

/// 本组件的日志 target（业务实现与 Cordis 适配器共用）。
pub(crate) const LOG_TARGET: &str = "codeagent_context_prompt_optimize";

pub use config::{OptimizeSettings, PromptOptimizerConfig, WorkspaceSettings};
pub use context_prompt_optimize::{ContextPromptOptimize, HARD_CAP_CHARS, PLUGIN_NAME};
