//! context-dtb：动态工具预算注入（`sr.session-dtb.budget-guidance`）。
//!
//! 工具调用预算提示以附件消息注入会话。
//!
//! | 事件 | 处理 | 注入 |
//! | --- | --- | --- |
//! | `session/created` | 新会话注入启动指引；子代理会话（创建参数带 `agentId`）合并注入 | 会话启动指引 |
//! | `session/state-restored` | 恢复会话前清掉同进程里的陈旧计数与波次状态 | 不注入 |
//! | `loop-lifecycle` 的 `BeforeLoopStart`（用户输入） | 重置工具窗口 + `conversation_turns += 1` + 清波次状态 | 完整初始策略 |
//! | `loop-lifecycle` 的 `AfterTurnEnd`（工具循环轮结束） | wave batching 后计数，命中 checkpoint 时提醒；子代理只计数不提醒 | 阶段提醒 |
//!
//! 每个会话只保留当前 Run 的窗口。仅在计划阶段完成时重估储备，首窗口和配置中的储备下限不变。
//! `BeforeLoopEnd` 释放匹配的窗口，迟到的轮末或结束事件不影响新窗口。
//!
//! 接线以用户裁决为准：不订阅 hook-management 事件；指引经 `SessionService` 写成 `dtb_guidance`
//! 子类型的附件消息，由 context-attachments 的序列化服务转成给模型的文本。所有入口先判
//! `!config.enabled` 短路（默认 `enabled: false`）。
//!
//! # 配置层链
//!
//! 设计口径：settings.json → 本地 `~/.cac.json` → 云端 `/function/query` → 内置默认值，逐字段
//! 覆盖（`function_spec/内核/Core-Context/会话/详细设计-内核-上下文-上下文管理.md` L982）。
//! 当前实现只接了前三者中的本地两层（settings.json 与 `.cac.json`）与默认值。
//!
//! # 未接线（BLOCKED / NOTE）
//!
//! - `BLOCKED(design: DTB 云端配置层契约要素缺失)`：设计只给了一句话——「云端
//!   `/function/query` API（带 auth/gray headers，5s 超时，内存级缓存）」，
//!   **没有**定义查询地址来源、鉴权令牌（设计别处写「复用登录域机制」，但本仓未向插件发布
//!   对外访问令牌服务）、灰度头的具体头名与取值来源、缓存失效策略与响应 JSON 形态。按「不猜」
//!   的原则暂不接线；超时值 [`CLOUD_QUERY_TIMEOUT`]（设计 5s）已就位，待设计补齐后再接。
//! - NOTE(context-dtb-telemetry)：事件总线 emit 不再等待——团队已定可观测统一由 `tracing` 承载，
//!   `dtb.session_start` / `dtb.checkpoint` 以 `tracing` 结构化字段落地（见
//!   [`TracingDtbTelemetry`]），因此无需动作。若将来事件总线成为唯一遥测出口，回看此处把
//!   telemetry 实现换成事件发布（调用点不变）。

mod config;
mod estimate;
mod events;
mod guidance;
mod inject;
mod progress;
mod tracker;
mod wave;

use std::sync::Arc;

use context_management_contracts::SessionId;
use context_management_contracts::context::context_dtb::{
    ConversationTurnState, DtbTelemetry, DynamicTurnConfig,
};

pub use config::{
    CLOUD_QUERY_TIMEOUT, CONFIG_OBJECT_KEY, ConfigLayer, DynamicTurnConfigPatch, local_cache_path,
    read_local_cache, resolve_config, settings_patch,
};
pub use guidance::{
    format_checkpoint_guidance, format_initial_guidance, format_session_start_guidance,
    format_subagent_start_guidance,
};
pub use inject::{DTB_GUIDANCE_SUBTYPE, GuidanceInjector, register_guidance_serializer};
pub use tracker::{
    TurnTracker, current_budget, is_extended, low_turns, midpoint_turns, over_budget_interval,
    record_response_turn, remaining_turns, reserve_critical_turns, reserve_low_turns,
    reserve_mid_turns,
};
pub use wave::{ResponseId, WAVE_GAP_MS, WaveBatch, WaveTracker};

/// 日志 target。
pub(crate) const LOG_TARGET: &str = "codeagent_context_dtb";

/// 遥测端口：设计稿走 `observability.emit` 事件总线，本仓没有该服务，默认实现落 `tracing`。
pub trait DtbTelemetrySink: Send + Sync {
    /// 发布一条遥测。
    fn emit(&self, telemetry: &DtbTelemetry);
}

/// 缺省遥测实现：以结构化 `tracing` 字段落地事件名、会话与计数。
///
/// `dtb.session_start` 用 info（每会话一条），`dtb.checkpoint` 用 debug（超预算周期会重复出现，
/// 避免刷日志）。这是当前选定方案：observability 契约只有操作事实记录，没有插件侧任意事件端口。
pub struct TracingDtbTelemetry;

impl DtbTelemetrySink for TracingDtbTelemetry {
    fn emit(&self, telemetry: &DtbTelemetry) {
        let conversation_id = telemetry.conversation_id.as_str();
        let event = telemetry.event;
        let tool_turns = telemetry.tool_turns;
        let conversation_turns = telemetry.conversation_turns;
        let budget = telemetry.budget;
        let phase = telemetry.phase;
        match event {
            "dtb.session_start" => {
                agent_telemetry::event!(Info, "dtb_telemetry_session_start");
                tracing::info!(
                    target: LOG_TARGET,
                    event,
                    conversation_id,
                    tool_turns,
                    conversation_turns,
                    budget,
                    "dtb_telemetry_session_start"
                )
            }
            _ => {
                agent_telemetry::event!(Debug, "dtb_telemetry_checkpoint");
                tracing::debug!(
                    target: LOG_TARGET,
                    event,
                    conversation_id,
                    tool_turns,
                    conversation_turns,
                    budget,
                    phase,
                    "dtb_telemetry_checkpoint"
                )
            }
        }
    }
}

/// 动态工具预算组件：持有配置、按会话隔离的轮次状态与波次状态。
pub struct ContextDtb {
    config: DynamicTurnConfig,
    tracker: TurnTracker,
    telemetry: Arc<dyn DtbTelemetrySink>,
}

impl ContextDtb {
    /// 用配置构造，遥测落 `tracing`。
    pub fn with_default_ports(config: DynamicTurnConfig) -> Self {
        Self::with_ports(config, Arc::new(TracingDtbTelemetry))
    }

    /// 用配置与遥测端口构造。
    pub fn with_ports(config: DynamicTurnConfig, telemetry: Arc<dyn DtbTelemetrySink>) -> Self {
        Self {
            config,
            tracker: TurnTracker::new(),
            telemetry,
        }
    }

    /// 生效配置。
    pub fn config(&self) -> &DynamicTurnConfig {
        &self.config
    }

    /// 是否启用（所有事件入口的第一道门）。
    pub fn enabled(&self) -> bool {
        self.config.enabled
    }

    /// 读一个会话的轮次状态快照（诊断与测试用）。
    pub fn tracker_snapshot(&self, conversation_id: &str) -> Option<ConversationTurnState> {
        self.tracker.snapshot(conversation_id)
    }

    /// 关闭或恢复会话时一起清理计划、波次和预算。
    pub fn forget_session(&self, session_id: &SessionId) {
        self.tracker.forget(session_id.as_str());
    }

    /// 发布一条遥测。
    pub(crate) fn emit(&self, telemetry: DtbTelemetry) {
        self.telemetry.emit(&telemetry);
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_dtb/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_dtb/dynamic.rs"]
mod dynamic;
