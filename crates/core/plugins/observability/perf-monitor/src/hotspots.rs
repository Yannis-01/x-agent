//! 热点聚合：仅聚合 span 事件，按 `module:name` 分组统计，总耗时降序。

use crate::events::PerfEvent;
use crate::timeline::parse_window;
use core_wire::responses::perf::{PerfHotspotRow, PerfHotspotsResponse};
use std::collections::BTreeMap;

#[cfg(test)]
#[path = "../tests/unit/hotspots/tests.rs"]
mod tests;

/// hotspots 的默认返回行数。
const DEFAULT_LIMIT: usize = 20;
/// hotspots 的返回行数上限。
const MAX_LIMIT: usize = 50;

/// 查询热点：窗口过滤后仅聚合 span，按 `module:name` 分组统计 `count`/`totalMs`/`maxMs`，
/// 按 `totalMs` 降序取前 `limit` 行（缺省 20、上限 50）；`totalSpans` 为窗口内 span 总数。
pub(crate) fn query_hotspots(
    events: &[PerfEvent],
    last: Option<&str>,
    limit: Option<i64>,
    now_ms: f64,
) -> PerfHotspotsResponse {
    let cutoff = last
        .and_then(parse_window)
        .map(|window| now_ms - window as f64);
    let mut groups: BTreeMap<(String, String), (f64, f64, f64)> = BTreeMap::new();
    let mut total_spans = 0.0;
    for event in events {
        let PerfEvent::Span(span) = event else {
            continue;
        };
        if let Some(cutoff) = cutoff
            && span.ts < cutoff
        {
            continue;
        }
        total_spans += 1.0;
        let key = (span.module.clone(), span.name.clone());
        let entry = groups.entry(key).or_insert((0.0, 0.0, f64::MIN));
        entry.0 += 1.0;
        entry.1 += span.duration_ms;
        entry.2 = entry.2.max(span.duration_ms);
    }
    let limit = limit
        .filter(|limit| *limit > 0)
        .map_or(DEFAULT_LIMIT, |limit| (limit as usize).min(MAX_LIMIT));
    let mut hotspots: Vec<PerfHotspotRow> = groups
        .into_iter()
        .map(|((module, name), (count, total_ms, max_ms))| PerfHotspotRow {
            module,
            name,
            count,
            total_ms,
            max_ms,
        })
        .collect();
    hotspots.sort_by(|left, right| {
        right
            .total_ms
            .partial_cmp(&left.total_ms)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    hotspots.truncate(limit);
    PerfHotspotsResponse {
        hotspots,
        total_spans,
    }
}
