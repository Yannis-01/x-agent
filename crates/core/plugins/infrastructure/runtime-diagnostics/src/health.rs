//! 健康检查结果的判定。探测与运行状态采集由宿主执行，这里只归并状态。

use serde::Serialize;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Healthy,
    Degraded,
    Unavailable,
    TimedOut,
    NotSelected,
    NotChecked,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckSource {
    Probe,
    Observation,
}

/// 没有活跃 fiber 时视为不可用；仍有未就绪 fiber 时只降级。
pub fn cordis_status(
    active_fibers: usize,
    pending_fibers: usize,
    transitioning_fibers: usize,
    unavailable_fibers: usize,
) -> CheckStatus {
    if active_fibers == 0 {
        CheckStatus::Unavailable
    } else if pending_fibers + transitioning_fibers + unavailable_fibers == 0 {
        CheckStatus::Healthy
    } else {
        CheckStatus::Degraded
    }
}

/// 缺失可选服务只降级，不阻断就绪；未选择与未知状态保持原语义。
pub fn wasi_status(state: &str, missing_optional_services: usize) -> CheckStatus {
    match state {
        "ready" if missing_optional_services > 0 => CheckStatus::Degraded,
        "ready" => CheckStatus::Healthy,
        "not_selected" => CheckStatus::NotSelected,
        _ => CheckStatus::Unavailable,
    }
}

/// 装配降级与探测窗口独立，也不覆盖更严重的探测结果。
pub fn worker_status(probe: CheckStatus, dependencies_degraded: bool) -> CheckStatus {
    if probe == CheckStatus::Healthy && dependencies_degraded {
        CheckStatus::Degraded
    } else {
        probe
    }
}

/// 维护退出要求本地依赖健康、插件列表未截断，且每个插件至多降级或未选择。
pub fn exit_ready(
    cordis: CheckStatus,
    sqlite: CheckStatus,
    plugins_truncated: bool,
    plugin_statuses: impl IntoIterator<Item = CheckStatus>,
) -> bool {
    cordis == CheckStatus::Healthy
        && sqlite == CheckStatus::Healthy
        && !plugins_truncated
        && plugin_statuses.into_iter().all(|status| {
            matches!(
                status,
                CheckStatus::Healthy | CheckStatus::Degraded | CheckStatus::NotSelected
            )
        })
}
