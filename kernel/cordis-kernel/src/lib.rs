//! CodeAgent 进程内插件运行时。

mod context;
mod effect;
mod event;
mod lifecycle;
mod loader;
mod observation;
mod panic_boundary;
mod plugin;
mod registry;
mod resources;
mod runtime;
mod service;
mod wait_graph;

pub use context::Context;
pub use effect::{
    CleanupFailure, CleanupFailureKind, EffectHandle, GenerationCancellation, GenerationClosed,
};
pub use event::*;
pub use lifecycle::*;
pub use loader::*;
pub use observation::*;
pub use plugin::*;
pub use resources::{ApplyContext, ResourceError};
pub use runtime::{Runtime, RuntimeSnapshot};
pub use service::{
    InjectSpec, Service, ServiceLookupError, ServicePublishError, ServiceRealm, ServiceRealmError,
};
