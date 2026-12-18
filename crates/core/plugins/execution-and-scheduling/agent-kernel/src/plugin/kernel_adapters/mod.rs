//! Product adapters around the pure execution kernel's four host ports.
mod events;
mod hooks;
mod tools;
pub use events::CommittedFactProjection;
pub(crate) use events::FactEvents;
pub(crate) use hooks::HostHooks;
pub(crate) use tools::GatedTools;
