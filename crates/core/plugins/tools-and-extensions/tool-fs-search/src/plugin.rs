//! Cordis adapters for the search tools. The composition root installs the
//! matching rewrite producers on the shared Runtime (see [`glob_rewriter`]
//! and [`grep_rewriter`]) and passes their receipts into each plugin's
//! configuration; the adapters only register definitions. Before policies
//! are supplied by the host through exact policy identities.

mod glob;
mod grep;
mod suite;

pub use glob::{GlobConfig, GlobPlugin, GlobPluginError};
pub use grep::{GrepConfig, GrepPlugin, GrepPluginError};
pub use suite::{ToolFsSearchConfig, ToolFsSearchPlugin, ToolFsSearchPluginError};

use crate::{GlobOptions, GrepEngineOptions};
use std::sync::Arc;
use tool_execution_contracts::{
    ToolCatalog, ToolInputRewriteInput, ToolInputRewriter, ToolRegistration, ToolRuntimeError,
    ToolRuntimeService,
};

/// Exact registration withdrawal shared by the Glob and Grep adapters.
struct SearchRegistration {
    runtime: Arc<ToolRuntimeService>,
    receipt: Option<ToolRegistration>,
}
impl SearchRegistration {
    fn new(runtime: Arc<ToolRuntimeService>, receipt: ToolRegistration) -> Self {
        Self {
            runtime,
            receipt: Some(receipt),
        }
    }
    fn unregister(mut self) -> Result<(), ToolRuntimeError> {
        match self.receipt.take() {
            Some(receipt) => match self.runtime.unregister(&receipt) {
                Ok(_) | Err(ToolRuntimeError::Unavailable) => Ok(()),
                Err(error) => Err(error),
            },
            None => Ok(()),
        }
    }
}
impl Drop for SearchRegistration {
    fn drop(&mut self) {
        if let Some(receipt) = self.receipt.take() {
            let _ = self.runtime.unregister(&receipt);
        }
    }
}

/// Only host-provided absolute workspace paths may replace the installation root.
pub(crate) fn workspace_path(
    origin: &tool_execution_contracts::ToolCallOrigin,
) -> Option<&std::path::Path> {
    let path = std::path::Path::new(origin.workspace_id()?.as_str());
    path.is_absolute().then_some(path)
}

/// Frozen effective Glob value for one bound definition. The composition root
/// installs this through the shared Runtime's input rewriter.
pub fn glob_rewriter(options: GlobOptions) -> ToolInputRewriter {
    Arc::new(move |input: Arc<ToolInputRewriteInput>| {
        let mut options = options.clone();
        Box::pin(async move {
            if input.is_required() {
                if let Some(path) = workspace_path(input.origin()) {
                    options.cwd = path.to_owned();
                }
                crate::glob::prepare(input.arguments().clone(), &options)
            } else {
                Ok(input.arguments().clone())
            }
        })
    })
}

/// Frozen effective Grep value for one bound definition.
pub fn grep_rewriter(options: GrepEngineOptions) -> ToolInputRewriter {
    Arc::new(move |input: Arc<ToolInputRewriteInput>| {
        let mut options = options.clone();
        Box::pin(async move {
            if input.is_required() {
                if let Some(path) = workspace_path(input.origin()) {
                    options.main_cwd = path.to_owned();
                }
                crate::grep::tool::prepare(input.arguments().clone(), &options)
            } else {
                Ok(input.arguments().clone())
            }
        })
    })
}
pub struct Factory;
pub struct Activation {
    handle: cordis_plugin_sdk::FiberHandle,
}
impl Factory {
    pub fn descriptor(
        &self,
    ) -> &'static core_contracts::plugin_descriptor::LogicalPluginDescriptor {
        crate::DESCRIPTOR
    }
    /// Reject accidental cross-L2 assembly. This is a wiring check, not an authorization credential.
    pub async fn activate<P: cordis_plugin_sdk::Plugin>(
        &self,
        context: &cordis_plugin_sdk::Context,
        component: P,
        config: P::Config,
    ) -> std::io::Result<Activation> {
        let source = std::any::type_name::<P>()
            .split("::")
            .next()
            .unwrap_or_default();
        if crate::DESCRIPTOR.crate_name != Some(source) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "component belongs to another logical plugin",
            ));
        }
        let handle = context
            .plugin(component, config)
            .await
            .map_err(std::io::Error::other)?;
        Ok(Activation { handle })
    }
}
impl Activation {
    pub fn fiber(&self) -> &cordis_plugin_sdk::FiberHandle {
        &self.handle
    }
    pub async fn deactivate(self) -> std::io::Result<cordis_plugin_sdk::DisposeReport> {
        self.handle.dispose().await.map_err(std::io::Error::other)
    }
}
