use crate::lifecycle::{Fiber, FiberId, FiberSnapshot};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

#[derive(Default)]
pub(crate) struct Registry {
    residents: Mutex<BTreeMap<FiberId, Arc<Fiber>>>,
}

impl Registry {
    pub(crate) fn admit(&self, fiber: Arc<Fiber>) {
        let previous = self.residents.lock().unwrap().insert(fiber.id(), fiber);
        assert!(previous.is_none(), "FiberId 在进程内唯一");
    }

    pub(crate) fn remove(&self, id: FiberId) {
        // 最后一个 Arc 的析构可能释放插件对象，必须在锁外执行。
        let removed = self.residents.lock().unwrap().remove(&id);
        drop(removed);
    }

    pub(crate) fn snapshot(&self) -> Vec<FiberSnapshot> {
        let residents: Vec<_> = self.residents.lock().unwrap().values().cloned().collect();
        residents.iter().map(|fiber| fiber.snapshot()).collect()
    }
}
