//! 登记表：槽位、按插件计数、快照与幂等撤销。撤销与采集可在不同线程同时发生，
//! 采集只持有登记的快照，不在执行回调期间持有表锁。

use super::CurrentValuesLimits;
use cordis_plugin_sdk::{GenerationCancellation, PluginIdentity};
use observability_service_contracts::registry::{AttributeDefinition, MetricDefinition};
use observability_service_contracts::{CurrentValueCallback, RegistrationError, Revocable};
use std::{
    collections::HashMap,
    sync::OnceLock,
    sync::{
        Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

/// 读登记表；锁被污染时沿用其中的数据，登记事实不因一次 panic 丢失。
pub(super) fn read(table: &RwLock<Table>) -> RwLockReadGuard<'_, Table> {
    table.read().unwrap_or_else(PoisonError::into_inner)
}

/// 写登记表；锁被污染时沿用其中的数据。
pub(super) fn write(table: &RwLock<Table>) -> RwLockWriteGuard<'_, Table> {
    table.write().unwrap_or_else(PoisonError::into_inner)
}

/// 一项登记的共享状态；撤销是幂等的。
pub(super) struct RegistrationInner {
    /// 登记的条目。
    pub metric: &'static MetricDefinition,
    /// 登记时声明的维度。
    pub dimensions: Vec<&'static AttributeDefinition>,
    /// 使用方的回调。
    pub callback: CurrentValueCallback,
    /// 发起登记的插件。
    pub owner: PluginIdentity,
    table: Weak<RwLock<Table>>,
    slot: OnceLock<usize>,
    revoked: AtomicBool,
    cancellation: GenerationCancellation,
}

impl RegistrationInner {
    /// 新建一项尚未入表的登记。
    pub(super) fn new(
        metric: &'static MetricDefinition,
        dimensions: Vec<&'static AttributeDefinition>,
        callback: CurrentValueCallback,
        owner: PluginIdentity,
        cancellation: GenerationCancellation,
        table: Weak<RwLock<Table>>,
    ) -> Self {
        Self {
            metric,
            dimensions,
            callback,
            owner,
            table,
            slot: OnceLock::new(),
            revoked: AtomicBool::new(false),
            cancellation,
        }
    }

    /// 撤销标志。
    pub(super) fn revoked(&self) -> &AtomicBool {
        &self.revoked
    }

    /// 是否已被显式撤销。
    pub(super) fn is_revoked(&self) -> bool {
        self.revoked.load(Ordering::Acquire)
    }
}

impl Revocable for RegistrationInner {
    fn revoke(&self) {
        if self.revoked.swap(true, Ordering::AcqRel) {
            return;
        }
        let (Some(table), Some(slot)) = (self.table.upgrade(), self.slot.get()) else {
            return;
        };
        let mut table = write(&table);
        drop(table.remove(*slot));
    }

    fn is_active(&self) -> bool {
        !self.is_revoked() && !self.cancellation.is_cancelled()
    }
}

/// 本代次全部登记的槽位表。
#[derive(Default)]
pub(super) struct Table {
    slots: Vec<Option<Arc<RegistrationInner>>>,
    free: Vec<usize>,
    per_plugin: HashMap<PluginIdentity, usize>,
    live: usize,
}

impl Table {
    /// 有效登记数。
    pub(super) fn live(&self) -> usize {
        self.live
    }

    /// 为 `owner` 预留一个槽位；任一上限已满时返回 `Capacity`，不改变已有登记。
    pub(super) fn admit(
        &mut self,
        owner: PluginIdentity,
        limits: CurrentValuesLimits,
    ) -> Result<usize, RegistrationError> {
        let full = self.live >= limits.total
            || self
                .per_plugin
                .get(&owner)
                .is_some_and(|count| *count >= limits.per_plugin);
        if full {
            return Err(RegistrationError::Capacity);
        }
        if let Some(slot) = self.free.pop() {
            return Ok(slot);
        }
        if self.slots.len() >= limits.total {
            return Err(RegistrationError::Capacity);
        }
        // 内存不足与容量耗尽同样报告为容量不足，调用方稍后可重试。
        self.slots
            .try_reserve(1)
            .map_err(|_| RegistrationError::Capacity)?;
        if !self.per_plugin.contains_key(&owner) {
            self.per_plugin
                .try_reserve(1)
                .map_err(|_| RegistrationError::Capacity)?;
        }
        self.slots.push(None);
        Ok(self.slots.len() - 1)
    }

    /// 把登记写入预留的槽位；槽位已被占用或不存在时不写入并返回 `false`。
    pub(super) fn insert(&mut self, slot: usize, inner: Arc<RegistrationInner>) -> bool {
        let Some(entry) = self.slots.get_mut(slot) else {
            return false;
        };
        if entry.is_some() {
            return false;
        }
        if inner.slot.set(slot).is_err() {
            return false;
        }
        *entry = Some(inner.clone());
        *self.per_plugin.entry(inner.owner).or_insert(0) += 1;
        self.live += 1;
        true
    }

    /// 归还一个没有写入登记的预留槽位。
    pub(super) fn release(&mut self, slot: usize) {
        if self.slots.get(slot).is_some_and(Option::is_none) && self.free.try_reserve(1).is_ok() {
            self.free.push(slot);
        }
    }

    /// 移除槽位里的登记；槽位为空时返回 `None`。
    pub(super) fn remove(&mut self, slot: usize) -> Option<Arc<RegistrationInner>> {
        let inner = self.slots.get_mut(slot)?.take()?;
        if let Some(count) = self.per_plugin.get_mut(&inner.owner) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.per_plugin.remove(&inner.owner);
            }
        }
        self.live = self.live.saturating_sub(1);
        if self.free.try_reserve(1).is_ok() {
            self.free.push(slot);
        }
        Some(inner)
    }

    /// 某个条目下全部未撤销的登记，顺序与入表顺序一致。
    pub(super) fn snapshot(&self, metric: &str) -> Vec<Arc<RegistrationInner>> {
        let mut out = Vec::new();
        for inner in self.slots.iter().flatten() {
            if inner.metric.name == metric && !inner.is_revoked() && out.try_reserve(1).is_ok() {
                out.push(inner.clone());
            }
        }
        out
    }
}

#[cfg(test)]
#[path = "../../tests/unit/current_values/table/tests.rs"]
mod tests;
