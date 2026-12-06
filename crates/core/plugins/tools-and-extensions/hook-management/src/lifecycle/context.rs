//! Process-wide soft disk budget; session ownership releases reservations on cleanup.
use std::sync::atomic::{AtomicU64, Ordering};
const CONTEXT_DISK_LIMIT_BYTES: u64 = 512 * 1024 * 1024;
static USED: AtomicU64 = AtomicU64::new(0);
pub(crate) struct ContextDirectory {
    directory: tempfile::TempDir,
    reserved: AtomicU64,
}
impl ContextDirectory {
    pub fn new() -> std::io::Result<Self> {
        Ok(Self {
            directory: tempfile::tempdir()?,
            reserved: AtomicU64::new(0),
        })
    }
    pub fn path(&self) -> &std::path::Path {
        self.directory.path()
    }
    pub fn reserve(&self, bytes: u64) -> bool {
        if USED
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(bytes)
                    .filter(|next| *next <= CONTEXT_DISK_LIMIT_BYTES)
            })
            .is_err()
        {
            return false;
        }
        self.reserved.fetch_add(bytes, Ordering::AcqRel);
        true
    }
}
impl Drop for ContextDirectory {
    fn drop(&mut self) {
        USED.fetch_sub(self.reserved.load(Ordering::Acquire), Ordering::AcqRel);
    }
}
