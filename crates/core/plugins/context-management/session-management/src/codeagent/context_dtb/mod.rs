//! context-dtb：动态工具预算注入（`sr.session-dtb.budget-guidance`）。
//!
//! 三个事件入口把「工具调用预算」提示以**附件消息**注入会话：
//!
//! | 事件 | 处理 | 注入 |
//! | --- | --- | --- |
//! | `session/created` | 新会话注入启动指引；子代理会话（创建参数带 `agentId`）合并注入 | 会话启动指引 |
//! | `session/state-restored` | 恢复会话前清掉同进程里的陈旧计数与波次状态 | 不注入 |
//! | `loop-lifecycle` 的 `BeforeLoopStart`（用户输入） | 重置工具窗口 + `conversation_turns += 1` + 清波次状态 | 完整初始策略 |
//! | `loop-lifecycle` 的 `AfterTurnEnd`（工具循环轮结束） | wave batching 后计数，命中 checkpoint 时提醒；子代理只计数不提醒 | 阶段提醒 |
//!
//! 接线以用户裁决为准：不订阅 hook-management 事件；指引经 `SessionService` 写成 `dtb_guidance`
//! 子类型的附件消息，由 context-attachments 的序列化服务转成给模型的文本。所有入口先判
//! `!config.enabled` 短路（默认 `enabled: false`）。
//!
//! # 未接线（TODO）
//!
//! - `TODO(context-dtb): 云端 /function/query 配置层未接线`：需要带 auth/gray headers 的 HTTP
//!   客户端与内存级缓存，当前层链是 settings.json → 本地 `~/.cac.json` → 默认值。
//! - NOTE(context-dtb-telemetry)：事件总线 emit 不再等待——团队已定可观测统一由 `tracing` 承载，
//!   `dtb.session_start` / `dtb.checkpoint` 以 `tracing` 结构化字段落地（见
//!   [`TracingDtbTelemetry`]），因此无需动作。若将来事件总线成为唯一遥测出口，回看此处把
//!   telemetry 实现换成事件发布（调用点不变）。

mod config;
mod events;
mod guidance;
mod inject;
mod tracker;
mod wave;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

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
            "dtb.session_start" => tracing::info!(
                target: LOG_TARGET,
                event,
                conversation_id,
                tool_turns,
                conversation_turns,
                budget,
                "dtb_telemetry_session_start"
            ),
            _ => tracing::debug!(
                target: LOG_TARGET,
                event,
                conversation_id,
                tool_turns,
                conversation_turns,
                budget,
                phase,
                "dtb_telemetry_checkpoint"
            ),
        }
    }
}

/// 动态工具预算组件：持有配置、按会话隔离的轮次状态与波次状态。
pub struct ContextDtb {
    config: DynamicTurnConfig,
    tracker: TurnTracker,
    waves: WaveTracker,
    /// 会话是否子代理会话：子代理只计数、不注入阶段提醒。
    subagents: Mutex<HashMap<String, bool>>,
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
            waves: WaveTracker::new(),
            subagents: Mutex::new(HashMap::new()),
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

    /// 会话是否子代理会话。
    fn is_subagent(&self, conversation_id: &str) -> bool {
        self.lock_subagents()
            .get(conversation_id)
            .copied()
            .unwrap_or(false)
    }

    /// 记录会话的子代理属性（会话开始时写一次）。
    fn remember_subagent(&self, conversation_id: &str, is_subagent: bool) {
        self.lock_subagents()
            .insert(conversation_id.to_owned(), is_subagent);
    }

    /// 会话结束：丢弃该会话的轮次、波次与属性状态。
    pub fn forget_session(&self, session_id: &SessionId) {
        let key = session_id.as_str();
        self.tracker.forget(key);
        self.waves.forget(key);
        self.lock_subagents().remove(key);
    }

    fn lock_subagents(&self) -> std::sync::MutexGuard<'_, HashMap<String, bool>> {
        self.subagents
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 发布一条遥测。
    pub(crate) fn emit(&self, telemetry: DtbTelemetry) {
        self.telemetry.emit(&telemetry);
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_dtb/tests.rs"]
mod tests;
