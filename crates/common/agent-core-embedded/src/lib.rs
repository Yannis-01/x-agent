//! Native Rust host assembly with a durable execution ledger.
//!
//! The embedding application owns its conversation history, model provider,
//! tool authorization and event delivery. No working directory or product
//! context is required. Reopening the ledger preserves fences, consumed
//! permits and unresolved outcomes; callers resume using persisted revisions.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::path::Path;
use std::sync::Arc;

use agent_core_kernel::{AgentKernel, KernelPorts};
use agent_core_spec::agent_kernel::{EventSink, KernelError, ModelPort, ToolPort};
use run_store_sqlite::sqlite::SqliteRunStore;

/// Independently assembled Rust host with explicit ownership of its ledger.
pub struct EmbeddedAgent {
    kernel: Arc<AgentKernel>,
    ledger: Arc<SqliteRunStore>,
}

impl EmbeddedAgent {
    /// Opens an execution ledger and assembles the four required ports.
    ///
    /// `ledger_path` identifies execution state, not conversation history.
    /// Authorization stays inside `tools`; pending human decisions must return
    /// `WaitingExternal` without blocking. Event acknowledgement must represent
    /// durable acceptance by the embedding application's event system.
    pub fn open(
        ledger_path: impl AsRef<Path>,
        model: Arc<dyn ModelPort>,
        tools: Arc<dyn ToolPort>,
        events: Arc<dyn EventSink>,
    ) -> Result<Self, KernelError> {
        let ledger = Arc::new(SqliteRunStore::open(ledger_path)?);
        let kernel = AgentKernel::new(KernelPorts::required(model, tools, ledger.clone(), events));
        Ok(Self { kernel, ledger })
    }

    /// Returns the execution and recovery interface for this host.
    pub fn kernel(&self) -> &Arc<AgentKernel> {
        &self.kernel
    }

    /// Returns the ledger for recovery scans and restricted mirror capabilities.
    pub fn ledger(&self) -> &Arc<SqliteRunStore> {
        &self.ledger
    }
}
