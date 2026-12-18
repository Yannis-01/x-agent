//! 样本查询服务的只读视图：所在代次取消后停止接纳查询，查询返回空。
//! 查询同步返回，只读内存，不加锁，不做 I/O。

use crate::store::MemorySampleStore;
use cordis_plugin_sdk::GenerationCancellation;
use lightweight_memory_monitor_contracts::services::MemorySampling;
use lightweight_memory_monitor_contracts::{
    LifecycleSample, LifecycleTrigger, MemorySample, SampleRange,
};

/// 按代次接纳查询的只读视图。
pub(crate) struct StoreView {
    store: MemorySampleStore,
    generation: GenerationCancellation,
}

impl StoreView {
    /// 以本代次的取消信号构造视图。
    pub(crate) fn new(store: MemorySampleStore, generation: GenerationCancellation) -> Self {
        Self { store, generation }
    }

    fn open(&self) -> bool {
        !self.generation.is_cancelled()
    }
}

impl MemorySampling for StoreView {
    fn latest(&self) -> Option<MemorySample> {
        self.open().then(|| self.store.latest()).flatten()
    }

    fn recent(&self, range: SampleRange) -> Vec<MemorySample> {
        if self.open() {
            self.store.recent(range)
        } else {
            Vec::new()
        }
    }

    fn lifecycle(&self, trigger: LifecycleTrigger) -> Option<LifecycleSample> {
        self.open().then(|| self.store.lifecycle(trigger)).flatten()
    }
}
