//! 时间线查询：窗口解析、过滤与截断。无效窗口不过滤（对齐旧 `parseWindow` 返回 null 的降级）。

use crate::events::PerfEvent;
use core_wire::responses::perf::PerfTimelineResponse;

#[cfg(test)]
#[path = "../tests/unit/timeline/tests.rs"]
mod tests;

/// timeline 的默认返回条数。
const DEFAULT_LIMIT: usize = 50;
/// timeline 的返回条数上限。
const MAX_LIMIT: usize = 200;

/// 解析时间窗口为毫秒：`^(\d+)([smh])$` 且数值为正；不匹配返回空（调用方不过滤）。
pub(crate) fn parse_window(value: &str) -> Option<u64> {
    let digits = value.chars().take_while(|ch| ch.is_ascii_digit()).count();
    let unit = value.chars().nth(digits)?;
    if digits == 0 || digits + 1 != value.chars().count() {
        return None;
    }
    let amount: u64 = value[..digits].parse().ok()?;
    if amount == 0 {
        return None;
    }
    let multiplier = match unit {
        's' => 1_000u64,
        'm' => 60_000u64,
        'h' => 3_600_000u64,
        _ => return None,
    };
    // 乘法溢出按无效窗口降级（不过滤），对齐旧系统浮点运算无溢出的行为。
    amount.checked_mul(multiplier)
}

/// 事件的时间戳（毫秒）。
fn event_ts(event: &PerfEvent) -> f64 {
    match event {
        PerfEvent::Sample(event) => event.ts,
        PerfEvent::Span(event) => event.ts,
        PerfEvent::Counter(event) => event.ts,
        PerfEvent::Mark(event) => event.ts,
    }
}

/// 按窗口过滤事件：`last` 无效或未设置时不过滤。
fn windowed(events: &[PerfEvent], last: Option<&str>, now_ms: f64) -> Vec<PerfEvent> {
    match last.and_then(parse_window) {
        Some(window) => {
            let cutoff = now_ms - window as f64;
            events
                .iter()
                .filter(|event| event_ts(event) >= cutoff)
                .cloned()
                .collect()
        }
        None => events.to_vec(),
    }
}

/// 查询时间线：窗口过滤后取最后 `limit` 条（缺省 50、上限 200），`total` 为窗口内总数（截断前）。
pub(crate) fn query_timeline(
    events: &[PerfEvent],
    last: Option<&str>,
    limit: Option<i64>,
    now_ms: f64,
) -> PerfTimelineResponse {
    let windowed = windowed(events, last, now_ms);
    let total = windowed.len() as f64;
    let limit = limit
        .filter(|limit| *limit > 0)
        .map_or(DEFAULT_LIMIT, |limit| (limit as usize).min(MAX_LIMIT));
    let take = windowed.len().min(limit);
    let events = windowed[windowed.len() - take..].to_vec();
    PerfTimelineResponse { events, total }
}
