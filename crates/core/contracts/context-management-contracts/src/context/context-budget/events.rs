//! context-budget 的事件契约。

use serde::Serialize;

/// 轮末预算检查使用的会话累计状态。
#[derive(Clone, Debug)]
pub struct BudgetTracker {
    pub continuation_count: u32,
    pub last_delta_tokens: u64,
    pub last_global_turn_tokens: u64,
    pub started_at: u64,
}

/// 预算停止判定可附带的完成记录，随 `TokenBudgetDecision::Stop` 返回。
#[derive(Clone, Debug, Serialize)]
pub struct BudgetCompletionEvent {
    pub continuation_count: u32,
    pub pct: u32,
    pub turn_tokens: u64,
    pub budget: u64,
    pub diminishing_returns: bool,
    pub duration_ms: u64,
}

/// 轮末预算检查的业务结果，描述继续注入提示或停止。
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "action")]
pub enum TokenBudgetDecision {
    Continue {
        nudge_message: String,
        continuation_count: u32,
        pct: u32,
        turn_tokens: u64,
        budget: u64,
    },
    Stop {
        /// 子代理或预算无效时停止，且不发完成事件。
        completion_event: Option<BudgetCompletionEvent>,
    },
}
