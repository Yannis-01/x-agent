//! Child plugins explicitly owned by one parent generation.
use super::PluginRunContext;
use crate::{FiberHandle, GenerationClosed, LifecycleError, Plugin, PreparedPlugin};
mod transfer;
mod tree;
pub use transfer::{AdoptPluginError, DetachPluginError, DetachedPlugin, OwnedPlugin};
pub(crate) use tree::OwnershipTree;

#[derive(Debug, thiserror::Error)]
pub enum MountError {
    #[error(transparent)]
    Closed(#[from] GenerationClosed),
    #[error(transparent)]
    Lifecycle(#[from] LifecycleError),
}
impl PluginRunContext {
    /// Parent cleanup owns this child; dropping a control handle does not unload it.
    /// Use mount_transferable when the unique transfer right needs to be retained.
    pub async fn mount<P: Plugin>(
        &self,
        prepared: PreparedPlugin<P>,
    ) -> Result<FiberHandle, MountError> {
        Ok(self.mount_transferable(prepared).await?.child().clone())
    }
}
