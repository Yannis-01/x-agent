//! CodeAgent host integration for the framework-independent AgentKernel.
//!
//! The execution loop lives in `agent-core-kernel`; this plugin owns Cordis
//! service publication, generation lifecycle, product event projection and
//! compatibility with the legacy extension protocol. Host authorization is
//! composed inside the ToolPort adapter rather than injected into the loop.
//!
//! Execution ledgers live in `run-store-sqlite`. The exports here preserve
//! existing consumers while native Rust hosts use `agent-core-embedded`
//! without a product context or a working directory. Event journals and
//! conversation history remain distinct from the transactional execution ledger.

#![warn(missing_docs)]
#![forbid(unsafe_code)]

mod descriptor;
pub mod digest;
pub mod r#loop;
pub mod plugin;
pub mod publish;
mod store;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use r#loop::{
    AgentKernel, DefaultContextAssembler, KernelHandle, KernelPorts, MemoryEventSink,
};
pub use plugin::host_context::{AgentKernelHostContextService, HostContextRegistry};
pub use plugin::{
    Activation, AgentKernelEventSinkConfig, AgentKernelEventSinkPlugin, AgentKernelPlugin,
    AgentRuntimeProviderPlugin, CommittedFactProjection, ContextBinder, SqliteRunStorePlugin,
};
pub use publish::{
    AgentKernelEventSinkService, FactProjector, GapResetRecorded, JournalPublicationBus,
    PROJECTION_VERSION, PUBLIC_EVENT_DOMAIN, ProjectionOutcome, PublicationBus, PublicationFailure,
    PublishCheckpoint, PublishCoordinator, PublishOutcome, PublishState, PublishStateStore,
    SqlitePublishStateStore, SseEventSink, SuppressedEvidence, TurnPublicationView,
    kind_default_suppress,
};
pub use store::sqlite::{SharedSqliteRunStore, SqliteRunStore};
pub use store::{MemoryRunStore, SharedRunStore};
