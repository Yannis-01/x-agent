//! goal 的用量核算：从用量摘要取 token 数，判断累计用量与预算的关系。
//!
//! 本模块只有纯函数：用量怎样累加到目标上、何时写入元数据，由 [`crate::goal::service`] 负责。
//!
//! [`check_budget`] 的三种结果是设计 6.3 节的三档：低于 80% 不做任何事，达到 80% 只记一条
//! 日志，达到 100% 时目标转为 `budget_limited`。

use agent_runtime_contracts::execution_and_scheduling::UsageSummary;

/// 新增的用量达到多少个 token 时写入一次元数据（设计 6.6 节、Q-04）。
///
/// 进程异常退出时，目标的已用 token 最多少记这个数。
pub const USAGE_WRITE_THRESHOLD: u64 = 2000;

/// 熔断的阈值：连续拒绝、连续评估失败、连续空转，任何一个达到这个次数时目标转为 `paused`
/// （设计 7.5 节）。
pub const CIRCUIT_BREAKER_LIMIT: u32 = 3;

/// 累计用量与预算的关系。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BudgetCheck {
    /// 低于预算的 80%。
    Below,
    /// 已达到预算的 80%，还没有用完。
    Warning,
    /// 已达到或超过预算。
    Reached,
}

/// 一次用量里的 token 数：输入与输出之和（设计 6.1 节）。
///
/// 模型请求次数和工具调用次数不是 token，不计入。两项之和超出 `u64` 时按 `u64::MAX` 计。
pub fn tokens_of(usage: &UsageSummary) -> u64 {
    usage.prompt_tokens.saturating_add(usage.completion_tokens)
}

/// 判断累计用量占预算的比例。
///
/// 没有预算时恒为 [`BudgetCheck::Below`]：不设预算的目标不因用量停下。
///
/// # 怎样比较而不溢出
///
/// 判定要比较 `tokens_used * 100` 与 `budget * 80`，两个乘积都会超出 `u64`。整数除法也不能
/// 直接用：`tokens_used / budget` 在 0 和 1 之间时恒为 0。做法是把两个数同时右移相同的位数，
/// 让移位后的数乘以 100 不溢出，再比较乘积。移位丢掉的低位最多让判定偏移一个很小的比例：
/// 两个数都不超过 2 的 54 次方时不发生移位，判定是精确的。token 预算远小于这个数。
pub fn check_budget(tokens_used: u64, token_budget: Option<u64>) -> BudgetCheck {
    let Some(budget) = token_budget else {
        return BudgetCheck::Below;
    };
    if tokens_used >= budget {
        return BudgetCheck::Reached;
    }
    // 移位后两个数都不超过 2 的 54 次方，乘以 100 不溢出。
    let bits = tokens_used.max(budget);
    let shift = (64 - bits.leading_zeros()).saturating_sub(54);
    if (tokens_used >> shift) * 100 >= (budget >> shift) * 80 {
        BudgetCheck::Warning
    } else {
        BudgetCheck::Below
    }
}
