//! CodeAgent 进程内插件运行时。

mod configuration;
mod context;
pub use configuration::{
    ConfigError, ConfigNext, ConfigPhase, ConfigRequest, ConfigValue, InternalConfig,
};
mod effect;
mod event;
mod execution;
mod lifecycle;
#[cfg(feature = "loader")]
pub mod loader;
mod logger;
mod microtask;
mod observation;
mod panic_boundary;
mod plugin;
mod registry;
mod resources;
mod runtime;
pub mod sdk;
mod service;
#[cfg(feature = "timer")]
pub mod timer;
mod wait_graph;

pub use context::{Context, ContextView, ContextViewId};
pub use effect::{
    AdoptCleanupError, CleanupFailure, CleanupFailureKind, CleanupOwnershipError,
    DetachCleanupError, DetachedCleanup, EffectHandle, EffectMeta, GenerationCancellation,
    GenerationClosed, OwnedCleanup,
};
pub use event::*;
pub use lifecycle::*;
pub use logger::*;
pub use observation::*;
pub use plugin::*;
pub use registry::{PluginGroupSnapshot, RegistryView, RemovalReport};
pub use resources::{
    AdoptPluginError, DetachPluginError, DetachedPlugin, EffectGroupFailure, MountError,
    OwnedPlugin, PluginRunContext, ResourceError, ResourceGroup, ServicePublication, TaskError,
    TaskHandle,
};
pub use runtime::{Runtime, RuntimeSnapshot};
pub use service::{
    DependencyInfo, ExtendedServiceRef, InjectSpec, InterceptError, InterceptedService,
    InternalGet, InternalSet, InvocableService, Service, ServiceCallError, ServiceControlError,
    ServiceExtension, ServiceGet, ServiceInfo, ServiceKind, ServiceLease, ServiceLookupError,
    ServiceNext, ServicePublishError, ServiceRead, ServiceRealm, ServiceRealmError, ServiceRef,
    ServiceSet, ServiceUpdateError, ServiceVisibility, TraceContext, Traceable, get_traceable,
};

#[cfg(test)]
#[path = "../tests/support/subprocess.rs"]
pub(crate) mod test_subprocess;
