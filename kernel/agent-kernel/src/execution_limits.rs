//! 模型用量核算和本机调用时限。

use agent_contracts::{CallContext, CancellationToken, ErrorCategory};
use std::{
    future::Future,
    time::{Duration, Instant},
};

const TURN_TIMEOUT: Duration = Duration::from_secs(1800);
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(120);
const TOOL_TIMEOUT: Duration = Duration::from_secs(60);
const CANCELLATION_CHECK_INTERVAL: Duration = Duration::from_millis(10);

#[cfg(test)]
#[path = "../tests/unit/execution_limits/tests.rs"]
mod tests;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KernelLimits {
    pub max_context_bytes: usize,
    pub max_tokens: u64,
    pub max_cost_micros: u64,
    pub turn_timeout: Duration,
    pub provider_timeout: Duration,
    pub tool_timeout: Duration,
}

impl KernelLimits {
    /// 资源上限由应用层生成，调用时限采用服务首版默认值。
    pub fn new(max_context_bytes: usize, max_tokens: u64, max_cost_micros: u64) -> Self {
        Self {
            max_context_bytes,
            max_tokens,
            max_cost_micros,
            turn_timeout: TURN_TIMEOUT,
            provider_timeout: PROVIDER_TIMEOUT,
            tool_timeout: TOOL_TIMEOUT,
        }
    }

    pub(crate) fn turn_deadline(&self, deadline: Instant) -> Instant {
        deadline.min(Instant::now() + self.turn_timeout.min(TURN_TIMEOUT))
    }

    pub(crate) fn provider_deadline(&self, deadline: Instant) -> Instant {
        deadline.min(Instant::now() + self.provider_timeout.min(PROVIDER_TIMEOUT))
    }

    pub(crate) fn tool_deadline(&self, deadline: Instant) -> Instant {
        deadline.min(Instant::now() + self.tool_timeout.min(TOOL_TIMEOUT))
    }
}

/// Provider 上报的单次调用用量。缓存命中数为输入 Token 的子集。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ModelUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub cost_micros: u64,
}

/// 累计实际用量可超过配置上限，便于准确报告最后一次调用造成的超额。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KernelUsage {
    pub input_tokens: u128,
    pub output_tokens: u128,
    pub cached_input_tokens: u128,
    pub cost_micros: u128,
}

impl KernelUsage {
    pub(crate) fn record(
        &mut self,
        usage: ModelUsage,
        limits: KernelLimits,
    ) -> Result<(), ErrorCategory> {
        self.input_tokens += u128::from(usage.input_tokens);
        self.output_tokens += u128::from(usage.output_tokens);
        self.cached_input_tokens += u128::from(usage.cached_input_tokens);
        self.cost_micros += u128::from(usage.cost_micros);
        if usage.cached_input_tokens > usage.input_tokens {
            return Err(ErrorCategory::Validation);
        }
        if self.total_tokens() > u128::from(limits.max_tokens)
            || self.cost_micros > u128::from(limits.max_cost_micros)
        {
            return Err(ErrorCategory::ResourceExhausted);
        }
        Ok(())
    }

    pub(crate) fn remaining_tokens(&self, limits: KernelLimits) -> u64 {
        u128::from(limits.max_tokens).saturating_sub(self.total_tokens()) as u64
    }

    pub(crate) fn remaining_cost(&self, limits: KernelLimits) -> u64 {
        u128::from(limits.max_cost_micros).saturating_sub(self.cost_micros) as u64
    }

    fn total_tokens(&self) -> u128 {
        self.input_tokens.saturating_add(self.output_tokens)
    }
}

pub(crate) fn check_active(
    token: &CancellationToken,
    call: &CallContext,
    deadline: Instant,
) -> Result<(), ErrorCategory> {
    if token.is_cancelled() || call.is_cancelled() {
        return Err(ErrorCategory::Cancelled);
    }
    if Instant::now() >= deadline {
        return Err(ErrorCategory::Timeout);
    }
    Ok(())
}

pub(crate) async fn guarded_call<T, F>(
    token: &CancellationToken,
    call: &CallContext,
    operation: impl FnOnce(CallContext) -> F,
) -> Result<T, ErrorCategory>
where
    F: Future<Output = Result<T, ErrorCategory>>,
{
    guard_operation(token, call, operation, false).await
}

/// 有副作用的驱动在收到取消或超时后仍须退场，再由应用层查询持久账本。
pub(crate) async fn guarded_call_until_complete<T, F>(
    token: &CancellationToken,
    call: &CallContext,
    operation: impl FnOnce(CallContext) -> F,
) -> Result<T, ErrorCategory>
where
    F: Future<Output = Result<T, ErrorCategory>>,
{
    guard_operation(token, call, operation, true).await
}

async fn guard_operation<T, F>(
    token: &CancellationToken,
    call: &CallContext,
    operation: impl FnOnce(CallContext) -> F,
    wait_for_completion: bool,
) -> Result<T, ErrorCategory>
where
    F: Future<Output = Result<T, ErrorCategory>>,
{
    check_active(token, call, call.deadline)?;
    let mut child_context = call.clone();
    let scope = CallCancellation(CancellationToken::new());
    child_context.cancellation_token = scope.0.clone();
    // 公共取消标记为同步原子状态，短周期检查可中断等待中的异步调用。
    let wait_for_cancel = async {
        loop {
            if token.is_cancelled() || call.is_cancelled() {
                return;
            }
            tokio::time::sleep(CANCELLATION_CHECK_INTERVAL).await;
        }
    };
    let operation = operation(child_context);
    tokio::pin!(operation);
    let interrupted = tokio::select! {
        biased;
        _ = wait_for_cancel => ErrorCategory::Cancelled,
        result = &mut operation => return result,
        _ = tokio::time::sleep_until(tokio::time::Instant::from_std(call.deadline)) => ErrorCategory::Timeout,
    };
    scope.0.cancel();
    if wait_for_completion {
        let _ = operation.await;
    }
    Err(interrupted)
}

struct CallCancellation(CancellationToken);

impl Drop for CallCancellation {
    fn drop(&mut self) {
        // 子操作的取消标记与 Turn 分离，超时和异常退出都只收束当前调用。
        self.0.cancel();
    }
}
