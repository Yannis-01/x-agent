use super::check_cancelled;
use core_contracts::CancellationToken;
use fs_contracts::{FsError, FsTargetKey};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

type LockTable = Mutex<HashMap<FsTargetKey, LockEntry>>;

#[derive(Default)]
struct LockEntry {
    lock: Arc<AsyncMutex<()>>,
    reservations: usize,
}

const CANCEL_POLL: Duration = Duration::from_millis(10);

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
    pub(crate) async fn acquire(
        &self,
        key: &FsTargetKey,
        signal: &CancellationToken,
    ) -> Result<TargetGuard, FsError> {
        let reservation = self.reserve(key);
        let wait = Arc::clone(&reservation.lock).lock_owned();
        tokio::pin!(wait);
        let guard = loop {
            check_cancelled(signal)?;
            tokio::select! {
                biased;
                guard = &mut wait => break guard,
                () = tokio::time::sleep(CANCEL_POLL) => {}
            }
        };
        Ok(TargetGuard {
            _guard: guard,
            _reservation: reservation,
        })
    }

    fn reserve(&self, key: &FsTargetKey) -> Reservation {
        let mut table = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let entry = table.entry(key.clone()).or_default();
        entry.reservations += 1;
        Reservation {
            table: self.0.clone(),
            key: key.clone(),
            lock: entry.lock.clone(),
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut table = self.table.lock().unwrap_or_else(|error| error.into_inner());
        let entry = table
            .get_mut(&self.key)
            .expect("an active reservation keeps its table entry");
        entry.reservations -= 1;
        if entry.reservations == 0 {
            table.remove(&self.key);
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/file_system/locks.rs"]
mod tests;
