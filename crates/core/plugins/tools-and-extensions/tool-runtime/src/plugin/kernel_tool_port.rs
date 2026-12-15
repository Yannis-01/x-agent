//! Cordis generation adapter publishing `agent_kernel.tool_port.v1`.
//!
//! The adapter injects the existing Tool Runtime service, freezes the trusted
//! catalog and hook audit, opens the durable receipt store and publishes the
//! object-safe ToolPort. Retirement closes new admission, cancels resident
//! prepared tokens and background workers, and joins real work; durable
//! receipts survive for cross-restart query.

use std::path::PathBuf;
use std::sync::Arc;

use agent_runtime_contracts::agent_kernel::{AgentKernelToolPortService, ToolDefinitionView};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use tokio::runtime::Handle;
use tool_execution_contracts::{ToolRuntimeError, ToolRuntimeService};

use crate::kernel_tool_port::{
    FrozenCatalog, KernelToolPort, SqliteReceiptStore, ToolContextFactory, ToolHookAudit,
};

/// Trusted assembly input of the ToolPort adapter.
#[derive(Clone)]
pub struct KernelToolPortConfig {
    /// Per-tool Before/Ask/Guards audit; unclassified tools fail closed.
    pub hook_audit: ToolHookAudit,
    /// Fixed tool catalog entries frozen for the generation.
    pub catalog: Vec<ToolDefinitionView>,
    /// Durable SQLite receipt store path.
    pub receipt_path: PathBuf,
    /// Trusted runtime call-context factory.
    pub context: ToolContextFactory,
    /// Assembly-scoped current owner, refreshed on provider generation changes.
    pub ownership:
        Arc<std::sync::Mutex<Option<Arc<crate::kernel_tool_port::ExecutionOwnerRegistry>>>>,
}

/// Publishes the AgentKernel ToolPort service over the Tool Runtime.
pub struct KernelToolPortPlugin;

impl Plugin for KernelToolPortPlugin {
    type Config = KernelToolPortConfig;
    type Input = Arc<KernelToolPortConfig>;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        AgentKernelToolPortService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(Arc::new(config))
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<ToolRuntimeService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let runtime = context
            .service_snapshot::<ToolRuntimeService>()
            .map_err(std::io::Error::other)?;
        let catalog = FrozenCatalog::new(input.catalog.clone()).map_err(std::io::Error::other)?;
        let receipts =
            Arc::new(SqliteReceiptStore::open(&input.receipt_path).map_err(std::io::Error::other)?);
        let port = KernelToolPort::new(
            runtime,
            input.context.clone(),
            input.hook_audit.clone(),
            receipts,
            catalog,
            Handle::current(),
        )
        .with_kernel_approvals();
        let owners = port.owners();
        // Refresh this assembly's lookup after provider replacement. Other
        // servers in the same process have independent ownership slots.
        *input
            .ownership
            .lock()
            .map_err(|_| std::io::Error::other("tool owner lock is poisoned"))? =
            Some(Arc::clone(&owners));
        context
            .defer("kernel-tool-port-owned-executions", move || async move {
                owners.drain().await;
                Ok::<(), ToolRuntimeError>(())
            })
            .map_err(std::io::Error::other)?;
        context
            .provide(Arc::new(AgentKernelToolPortService {
                api: Box::new(port),
            }))
            .map_err(std::io::Error::other)?;
        Ok(())
    }
}
