//! Parent links for cleanup responsibility, independent of spawn provenance.
use crate::{CleanupOwnershipError, FiberId};
use std::collections::BTreeMap;
#[derive(Default)]
pub(crate) struct OwnershipTree(BTreeMap<FiberId, FiberId>);
impl OwnershipTree {
    pub(super) fn attach(
        &mut self,
        child: FiberId,
        parent: FiberId,
    ) -> Result<(), CleanupOwnershipError> {
        if self.0.contains_key(&child) {
            return Err(CleanupOwnershipError::AlreadyAttached);
        }
        let mut at = parent;
        loop {
            if at == child {
                return Err(CleanupOwnershipError::OwnershipCycle);
            }
            match self.0.get(&at) {
                Some(next) => at = *next,
                None => break,
            }
        }
        self.0.insert(child, parent);
        Ok(())
    }
    pub(super) fn detach(&mut self, child: FiberId, parent: FiberId) {
        if self.0.get(&child) == Some(&parent) {
            self.0.remove(&child);
        }
    }
}
