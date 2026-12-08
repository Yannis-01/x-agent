//! `context-token-meter`：估算域合并体（原 context-estimate / context-category / context-usage 三合一）。
//!
//! 职责边界（设计 §3.1.6.4 / 树行 30）：本插件自持 token 计量与估算的全部口径——
//! `get_token` 统一入口、字符级与消息级粗估、usage 锚点读取、附件专属预估注册、分类计量与
//! 精确计数包装入口；`/context` 的命令入口与报告编排归 `context` 插件，本插件只提供计量。
//!
//! 估算链（按用户裁决的三级口径）：countTokens API / usage 锚点 → 本地 BPE 词表精确计数 →
//! 采样加权粗估。
//!
//! 模块划分：
//! - `anchors`：usage 锚点判定与回溯（估算链第一级）；
//! - `breakdown`：估算链结果组装与埋点；
//! - `stats`：构成分解与重复读取折算；
//! - `tokenizer`：按模型族选择的本地 BPE 词表；
//! - `estimation`：采样加权粗估与块级折算（本地词表不可用时的兜底）。

mod anchors;
mod breakdown;
#[allow(clippy::module_inception, reason = "插件模块与所属子域同名")]
mod context_token_meter;
pub mod estimation;
mod stats;
mod tokenizer;

use context_management_contracts::session::Message;
use core_contracts::ModelRef;

/// 本插件的日志 target：子模块共用同一 target，按 `codeagent_context_token_meter=debug` 过滤。
pub(super) const LOG_TARGET: &str = "codeagent_context_token_meter";

pub use context_token_meter::ContextTokenMeter;
pub use stats::{AttachmentTokensByName, BreakdownByType, ToolTokensByName};
pub use tokenizer::LocalTokenizer;

/// 按类型明细的查询服务（本 crate 的扩展，不进外部契约）。
///
/// 契约的 `ContextTokenMeterApi` 只暴露汇总口径，而 `/context` 的
/// `messageBreakdown.toolCallsByType` / `attachmentsByType` 需要按名字聚合的明细，
/// 因此本 crate 在发布 `ContextTokenMeterService` 之外再发布这个服务。
#[derive(Clone)]
pub struct ContextTokenBreakdownService {
    meter: ContextTokenMeter,
}

impl ContextTokenBreakdownService {
    /// 用已发布的计量器构造明细服务，两者共享同一套估算。
    pub fn new(meter: ContextTokenMeter) -> Self {
        Self { meter }
    }

    /// 工具按名拆分调用/结果 token，附件按类型拆分 token。
    pub fn breakdown_by_type(&self, model: &ModelRef, messages: &[Message]) -> BreakdownByType {
        self.meter.breakdown_by_type(model, messages)
    }
}
