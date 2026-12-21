//! Memory index contract plugin and implementation registry.

//! The logical owner is stable while its Cordis components retain their service names.
pub(crate) mod registry;

pub use crate::descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use crate::plugin::memory_index::MemoryIndexPlugin;
pub use crate::plugin::{Activation, Factory};
pub use registry::MemoryIndexRegistry;
