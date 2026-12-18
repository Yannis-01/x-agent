//! 数据点缓冲：回调提交的每个数据点在这里校验，取值越界的维度归入保留值。

use observability_service_contracts::registry::{
    AttributeDefinition, MetricDefinition, OTHER_DIMENSION_VALUE,
};
use observability_service_contracts::{AttributeValue, CurrentValue, ObserveError, ValueObserver};
use std::{
    borrow::Cow,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

/// 一个通过校验的数据点。
pub(super) struct Point {
    /// 数据点取值。
    pub value: CurrentValue,
    /// 维度名与归并后的取值，顺序与登记时声明的一致。
    pub dimensions: Vec<(&'static str, AttributeValue)>,
}

/// 回调一次调用期间的提交接口；每次采集对每项登记新建一个。
pub(super) struct PointBuffer<'a> {
    metric: &'static MetricDefinition,
    dimensions: &'a [&'static AttributeDefinition],
    revoked: &'a AtomicBool,
    violations: &'a AtomicU64,
    limit: usize,
    points: Vec<Point>,
    folded: u64,
}

impl<'a> PointBuffer<'a> {
    /// 为一项登记新建缓冲；内存不足时返回 `None`。
    pub(super) fn new(
        metric: &'static MetricDefinition,
        dimensions: &'a [&'static AttributeDefinition],
        revoked: &'a AtomicBool,
        limit: usize,
        violations: &'a AtomicU64,
    ) -> Option<Self> {
        let mut points = Vec::new();
        points.try_reserve(limit).ok()?;
        Some(Self {
            metric,
            dimensions,
            revoked,
            violations,
            limit,
            points,
            folded: 0,
        })
    }

    /// 本次调用中归入保留值的维度值个数。
    pub(super) fn folded(&self) -> u64 {
        self.folded
    }

    /// 取出通过校验的数据点。
    pub(super) fn into_points(self) -> Vec<Point> {
        self.points
    }
}

impl ValueObserver for PointBuffer<'_> {
    fn observe(
        &mut self,
        value: CurrentValue,
        dimensions: &[AttributeValue],
    ) -> Result<(), ObserveError> {
        if self.revoked.load(Ordering::Acquire) {
            return Err(ObserveError::Revoked);
        }
        if value.number_type() != self.metric.number {
            return Err(ObserveError::NumberTypeMismatch {
                expected: self.metric.number,
                actual: value.number_type(),
            });
        }
        if dimensions.len() != self.dimensions.len() {
            return Err(ObserveError::DimensionCount {
                expected: self.dimensions.len(),
                actual: dimensions.len(),
            });
        }
        if self.points.len() >= self.limit {
            return Err(ObserveError::TooManyPoints);
        }
        let mut folded = Vec::new();
        // 分配失败无法与数量超限区分，按同一错误报告；回调可据此放弃本周期。
        folded
            .try_reserve(dimensions.len())
            .map_err(|_| ObserveError::TooManyPoints)?;
        for (definition, dimension) in self.dimensions.iter().zip(dimensions) {
            let AttributeValue::Text(text) = dimension;
            let text: &str = text;
            if definition.values.contains(&text) {
                folded.push((definition.name, dimension.clone()));
            } else {
                self.violations.fetch_add(1, Ordering::Relaxed);
                self.folded += 1;
                folded.push((
                    definition.name,
                    AttributeValue::Text(Cow::Borrowed(OTHER_DIMENSION_VALUE)),
                ));
            }
        }
        self.points.push(Point {
            value,
            dimensions: folded,
        });
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../tests/unit/current_values/validate/tests.rs"]
mod tests;
