//! Environment driven deferral policy.

use std::{ffi::OsString, sync::Arc};
use tool_deferred_discovery_contracts::{
    ContextWindowReader, ToolSearchMode, auto_enabled, auto_percent, resolve_mode,
};
use tool_execution_contracts::{DeferralContext, ToolDeferralPolicy};

pub use tool_deferred_discovery_contracts::{DISABLE_EXPERIMENTAL_BETAS, ENABLE_TOOL_SEARCH};

/// Reads one environment variable, mirroring `std::env::var_os`.
pub type ReadVariable = Arc<dyn Fn(&str) -> Option<OsString> + Send + Sync>;

/// Decides deferral from `ENABLE_TOOL_SEARCH` on every request.
///
/// The variables are read again on each call, so a change made after the
/// process started applies to the next request.
pub struct EnvToolDeferralPolicy {
    windows: Arc<dyn ContextWindowReader>,
    read: ReadVariable,
}

impl EnvToolDeferralPolicy {
    /// Reads the variables from the process environment.
    pub fn new(windows: Arc<dyn ContextWindowReader>) -> Self {
        Self::with_reader(
            windows,
            Arc::new(|name| crate::env_access::ENVIRONMENT.var_os(name)),
        )
    }

    /// Reads the variables through the supplied function.
    pub fn with_reader(windows: Arc<dyn ContextWindowReader>, read: ReadVariable) -> Self {
        Self { windows, read }
    }
}

impl ToolDeferralPolicy for EnvToolDeferralPolicy {
    fn should_defer(&self, context: DeferralContext<'_>) -> bool {
        let enable =
            (self.read)(ENABLE_TOOL_SEARCH).map(|value| value.to_string_lossy().into_owned());
        let betas = (self.read)(DISABLE_EXPERIMENTAL_BETAS)
            .map(|value| value.to_string_lossy().into_owned());
        match resolve_mode(enable.as_deref(), betas.as_deref()) {
            ToolSearchMode::Standard => false,
            ToolSearchMode::Always => true,
            ToolSearchMode::Auto => {
                let percent = auto_percent(enable.as_deref());
                match self
                    .windows
                    .effective_context_window(context.session_id, context.model)
                {
                    Some(window) => auto_enabled(context.deferrable_chars, window, percent),
                    None => true,
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/policy.rs"]
mod tests;
