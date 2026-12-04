//! Exact registration withdrawal shared by the real Read and Write adapters.
use std::sync::Arc;
use tool_execution_contracts::ToolRuntimeService;
use tool_execution_contracts::{ToolCatalog, ToolRegistration, ToolRuntimeError};

pub(super) struct FileRegistration {
    runtime: Arc<ToolRuntimeService>,
    receipt: Option<ToolRegistration>,
}
impl FileRegistration {
    pub(super) fn new(runtime: Arc<ToolRuntimeService>, receipt: ToolRegistration) -> Self {
        Self {
            runtime,
            receipt: Some(receipt),
        }
    }
    pub(super) fn unregister(mut self) -> Result<(), ToolRuntimeError> {
        match self.receipt.take() {
            Some(receipt) => match self.runtime.unregister(&receipt) {
                Ok(_) | Err(ToolRuntimeError::Unavailable) => Ok(()),
                Err(error) => Err(error),
            },
            None => Ok(()),
        }
    }
}
impl Drop for FileRegistration {
    fn drop(&mut self) {
        if let Some(receipt) = self.receipt.take() {
            let _ = self.runtime.unregister(&receipt);
        }
    }
}
