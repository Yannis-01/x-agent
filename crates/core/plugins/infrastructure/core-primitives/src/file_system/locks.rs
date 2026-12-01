use core_contracts::fs::FsTargetKey;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

type LockTable = Mutex<HashMap<FsTargetKey, Weak<AsyncMutex<()>>>>;

#[derive(Default)]
pub(crate) struct TargetLocks(Arc<LockTable>);

struct Reservation {
    table: Arc<LockTable>,
    key: FsTargetKey,
    lock: Arc<AsyncMutex<()>>,
}

pub(crate) struct TargetGuard {
    // Drop the locked guard before releasing the reservation.
    _guard: OwnedMutexGuard<()>,
    _reservation: Reservation,
}

impl TargetLocks {
    pub(crate) async fn acquire(&self, key: &FsTargetKey) -> TargetGuard {
        let reservation = self.reserve(key);
        let guard = reservation.lock.clone().lock_owned().await;
        TargetGuard {
            _guard: guard,
            _reservation: reservation,
        }
    }

    fn reserve(&self, key: &FsTargetKey) -> Reservation {
        let mut table = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let entry = table.entry(key.clone()).or_default();
        let lock = entry.upgrade().unwrap_or_else(|| {
            let lock = Arc::new(AsyncMutex::new(()));
            *entry = Arc::downgrade(&lock);
            lock
        });
        Reservation {
            table: self.0.clone(),
            key: key.clone(),
            lock,
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut table = self.table.lock().unwrap_or_else(|error| error.into_inner());
        if Arc::strong_count(&self.lock) == 1 {
            table.remove(&self.key);
        }
    }
}
