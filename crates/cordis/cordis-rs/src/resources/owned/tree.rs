//! Parent links for cleanup responsibility, independent of spawn provenance.
use super::transfer::Owner;
use crate::{CleanupOwnershipError, FiberId};
use std::{
    collections::BTreeMap,
    sync::{Mutex, Weak},
};
type ParentLink = (FiberId, Weak<Mutex<Option<Owner>>>);
#[derive(Default)]
pub(crate) struct OwnershipTree(BTreeMap<FiberId, ParentLink>);
impl OwnershipTree {
    pub(crate) fn owner(&self, child: FiberId) -> Option<Owner> {
        let link = self.0.get(&child)?.1.upgrade()?;
        link.lock().expect("child owner").clone()
    }
    pub(super) fn attach(
        &mut self,
        child: FiberId,
        parent: FiberId,
        link: Weak<Mutex<Option<Owner>>>,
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
                Some((next, _)) => at = *next,
                None => break,
            }
        }
        self.0.insert(child, (parent, link));
        Ok(())
    }
    pub(super) fn detach(&mut self, child: FiberId, parent: FiberId) {
        if self
            .0
            .get(&child)
            .is_some_and(|(owner, _)| *owner == parent)
        {
            self.0.remove(&child);
        }
    }
}
