//! 文本工具与记忆共用精确包调用围栏和健康采样，先校验业务回执再记样本。

use crate::{plugin_inventory::WasiDispatchFence, service::critical_policy::PolicyService};
use codeagent_plugin_sandbox_isolation::wasm_host::{
    HostError, ResourceKind, VerifiedWasiComponent, WasiProbeExecution,
};
use core_contracts::{CallContext, ErrorCategory};
use std::sync::Weak;
use tokio::time::Instant;

pub(crate) enum WasiCallKind {
    Business,
    Probe(WasiProbeExecution),
}

impl WasiCallKind {
    pub(crate) fn probe_execution(&self) -> Option<&WasiProbeExecution> {
        match self {
            Self::Business => None,
            Self::Probe(execution) => Some(execution),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WasiProbeOutcome {
    Healthy,
    GuestFailed,
    Deferred,
}

pub(crate) enum WasiCallError {
    Guest(ErrorCategory),
    Deferred(ErrorCategory),
}

impl WasiCallError {
    pub(crate) fn from_host(error: HostError) -> Self {
        let guest = matches!(
            error,
            HostError::GuestTrap(_) | HostError::InvalidGuestMemory
        );
        let category = match error {
            HostError::ResourceExhausted(ResourceKind::Deadline) => ErrorCategory::Timeout,
            HostError::ResourceExhausted(_) => ErrorCategory::ResourceExhausted,
            HostError::Cancelled => ErrorCategory::Cancelled,
            _ => ErrorCategory::Unavailable,
        };
        // 实际资源耗尽会独立封存，宿主拥塞、调用方超时、取消均不构成来宾故障。
        if guest {
            Self::Guest(category)
        } else {
            Self::Deferred(category)
        }
    }

    pub(crate) fn category(self) -> ErrorCategory {
        match self {
            Self::Guest(category) | Self::Deferred(category) => category,
        }
    }

    pub(crate) fn probe_outcome(&self) -> WasiProbeOutcome {
        match self {
            Self::Guest(_) => WasiProbeOutcome::GuestFailed,
            Self::Deferred(_) => WasiProbeOutcome::Deferred,
        }
    }

    pub(crate) fn probe_wait_ended(
        context: &CallContext,
        execution: &WasiProbeExecution,
        policy_active: impl FnOnce() -> bool,
    ) -> Self {
        if context.is_cancelled() {
            return Self::Deferred(ErrorCategory::Cancelled);
        }
        if std::time::Instant::now() < context.deadline {
            return Self::Deferred(ErrorCategory::Unavailable);
        }
        // 等待宿主额度、磁盘校验或结果解码超时不能归咎于来宾。
        Self::probe_timeout(execution.expire(), policy_active())
    }

    fn probe_timeout(entered_guest: bool, policy_active: bool) -> Self {
        match (entered_guest, policy_active) {
            (_, false) => Self::Deferred(ErrorCategory::Unavailable),
            (true, true) => Self::Guest(ErrorCategory::Timeout),
            (false, true) => Self::Deferred(ErrorCategory::Timeout),
        }
    }
}

pub(crate) fn policy_active(policy: &Weak<PolicyService>) -> bool {
    policy.upgrade().is_some_and(|service| service.is_active())
}

pub(crate) fn invoke<T>(
    component: &VerifiedWasiComponent,
    fence: &WasiDispatchFence,
    policy: &Weak<PolicyService>,
    context: &CallContext,
    kind: WasiCallKind,
    input: &[u8],
    decode: impl FnOnce(&[u8]) -> Result<T, ErrorCategory>,
) -> Result<T, WasiCallError> {
    let invocation = fence.enter().map_err(WasiCallError::Deferred)?;
    let Some(policy) = policy.upgrade().filter(|policy| policy.is_active()) else {
        return Err(WasiCallError::Deferred(ErrorCategory::Unavailable));
    };
    let identity = component.identity();
    if context
        .plugin_id
        .as_ref()
        .is_some_and(|id| id.as_str() != identity.plugin_id)
        || context
            .plugin_version
            .as_ref()
            .is_some_and(|version| version.as_str() != identity.version)
    {
        return Err(WasiCallError::Deferred(ErrorCategory::PermissionDenied));
    }
    if component.exhausted_resource().is_some() {
        return Err(WasiCallError::Deferred(ErrorCategory::Unavailable));
    }
    let sample = match (&kind, component.runtime_health()) {
        (WasiCallKind::Business, Some(health)) => Some(
            health
                .admit_call(Instant::now().into_std())
                .ok_or(WasiCallError::Deferred(ErrorCategory::Unavailable))?,
        ),
        // 由启动、切换或冷却监督器签发的合成调用不占用业务租约。
        _ => None,
    };
    let probe = kind.probe_execution();
    // 阻塞队列和包围栏之后复核装配时固定的 Policy 代。闭合代不接纳来宾或合成探测。
    if !policy.is_active() {
        return Err(WasiCallError::Deferred(ErrorCategory::Unavailable));
    }
    let output = match probe {
        Some(execution) => component.invoke_probe(
            input,
            context.deadline,
            &context.cancellation_token,
            invocation.cancellation(),
            execution,
        ),
        None => component.invoke_with_package_cancellation(
            input,
            context.deadline,
            &context.cancellation_token,
            invocation.cancellation(),
        ),
    };
    let result = output
        .map_err(|error| {
            if error == HostError::ResourceExhausted(ResourceKind::Deadline)
                && let Some(execution) = probe
            {
                WasiCallError::probe_timeout(execution.expire(), policy.is_active())
            } else {
                WasiCallError::from_host(error)
            }
        })
        .and_then(|output| decode(&output).map_err(WasiCallError::Guest));
    // 在阻塞任务和原调用预算内复核。合成探测不会在预算外再次查询撤销。
    fence.check_result().map_err(WasiCallError::Deferred)?;
    if matches!(result, Err(WasiCallError::Deferred(_))) {
        return result;
    }
    // 调用方在业务解码期间撤回或到期，迟到回执既不交付，也不纳入窗口。
    if context.is_cancelled() {
        return Err(WasiCallError::Deferred(ErrorCategory::Cancelled));
    }
    if std::time::Instant::now() >= context.deadline {
        return Err(probe.map_or(
            WasiCallError::Deferred(ErrorCategory::Timeout),
            |execution| WasiCallError::probe_wait_ended(context, execution, || policy.is_active()),
        ));
    }
    // 运行中关闭 Policy 时，迟到回执不交付，也不改变来宾健康窗口。
    if !policy.is_active() {
        return Err(WasiCallError::Deferred(ErrorCategory::Unavailable));
    }
    if let Some(sample) = sample {
        sample.record(Instant::now().into_std(), result.is_err());
    }
    result
}

#[cfg(test)]
#[path = "../../tests/unit/wasi_tool/invocation/tests.rs"]
mod tests;
