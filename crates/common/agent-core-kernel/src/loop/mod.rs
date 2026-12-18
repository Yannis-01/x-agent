//! Single-writer execution, recovery and control state machine.
mod context;
mod driver;
pub mod hooks;
mod kernel;
mod spawn;
mod view;
pub use context::DefaultContextAssembler;

/// Reserve a stable response identity before the first text delta. Physical
/// attempts are unique across runs and fencing generations.
pub fn model_response_id(
    attempt: &agent_core_spec::agent_kernel::AttemptId,
) -> agent_core_spec::agent_kernel::FactId {
    agent_core_spec::agent_kernel::FactId::new(format!("f-model-{}", attempt.as_str()))
}
pub use hooks::*;
pub use kernel::{AgentKernel, KernelHandle, KernelPorts, run_id_for};
pub use spawn::{LoopSpawner, ThreadSpawner};
