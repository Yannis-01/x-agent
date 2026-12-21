//! Process-wide active memory index registry.

use std::sync::{Arc, RwLock};

use context_management_contracts::memory::{
    FindRelevantMemoriesOptions, MemoryError, MemoryIndex, MemoryIndexApi, RelevantMemory,
};

/// Holds the single active memory index implementation registered by a provider plugin.
#[derive(Default)]
pub struct MemoryIndexRegistry {
    active: RwLock<Option<Arc<dyn MemoryIndex>>>,
}

impl MemoryIndexRegistry {
    /// Create an empty registry.
    pub fn new() -> Self {
        Self::default()
    }
}

fn read_active(
    lock: &RwLock<Option<Arc<dyn MemoryIndex>>>,
) -> Result<Option<Arc<dyn MemoryIndex>>, MemoryError> {
    lock.read()
        .map(|guard| guard.clone())
        .map_err(|_| MemoryError::Internal("memory index registry lock poisoned".into()))
}

impl MemoryIndexApi for MemoryIndexRegistry {
    fn register_index(&self, index: Arc<dyn MemoryIndex>) -> Result<(), MemoryError> {
        let mut active = self
            .active
            .write()
            .map_err(|_| MemoryError::Internal("memory index registry lock poisoned".into()))?;
        match active.as_ref() {
            Some(existing) if Arc::ptr_eq(existing, &index) => Ok(()),
            Some(_) => Err(MemoryError::Internal(
                "memory index implementation is already registered".into(),
            )),
            None => {
                *active = Some(index);
                Ok(())
            }
        }
    }

    fn unregister_index(&self, index: &Arc<dyn MemoryIndex>) -> Result<(), MemoryError> {
        let mut active = self
            .active
            .write()
            .map_err(|_| MemoryError::Internal("memory index registry lock poisoned".into()))?;
        if active
            .as_ref()
            .is_some_and(|existing| Arc::ptr_eq(existing, index))
        {
            *active = None;
        }
        Ok(())
    }

    fn find_relevant(
        &self,
        query: &str,
        memory_dir: &str,
        opts: &FindRelevantMemoriesOptions,
    ) -> Result<Vec<RelevantMemory>, MemoryError> {
        if opts
            .cancel_signal
            .as_ref()
            .is_some_and(core_contracts::CancellationToken::is_cancelled)
        {
            return Ok(Vec::new());
        }
        match read_active(&self.active)? {
            Some(index) => index.find_relevant(query, memory_dir, opts),
            None => Ok(Vec::new()),
        }
    }
}
