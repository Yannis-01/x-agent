//! Model interaction capture from Agent Runtime and model service events.
//!
//! Nothing here touches an HTTP client or a provider plugin. The Agent Runtime
//! already publishes the assembled request messages on its `ModelRequest` phase
//! hook and publishes reply chunks/blocks as notification events; the model
//! service publishes its outbound attempts as request events.

mod attempt;
mod attempt_listeners;
mod listeners;
mod page;
mod request;
mod store;
mod view;

pub(crate) use listeners::mount;
pub(crate) use page::NetworkPage;
pub(crate) use store::{BlockRecord, ChunkRecord, NetworkStore};
