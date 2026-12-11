//! Cordis adapter entry for the `tool_notebook` L2 plugin. The composition
//! root installs the matching rewrite producer and before policy on the shared
//! Runtime and passes their exact receipts into the plugin configuration; the
//! adapter only registers the definition.

mod factory;
mod suite;

pub use factory::{Activation, Factory};
pub use suite::{NotebookEditConfig, NotebookEditPlugin, NotebookEditPluginError};

use crate::NotebookEditOptions;
use std::sync::{Arc, OnceLock};
use tool_execution_contracts::{
    PreToolDecision, ToolBeforeEvaluator, ToolBeforeFuture, ToolInputRewriteInput,
    ToolInputRewriter, ToolPolicyInput, ToolRegistrationReference,
};

/// Frozen effective NotebookEdit value for one bound definition. The
/// composition root installs this through the shared Runtime's input rewriter.
pub fn notebook_edit_rewriter(options: NotebookEditOptions) -> ToolInputRewriter {
    Arc::new(move |input: Arc<ToolInputRewriteInput>| {
        let options = options.clone();
        Box::pin(async move {
            if input.is_required() {
                crate::notebook::rewrite(input.arguments().clone(), &options)
            } else {
                Ok(input.arguments().clone())
            }
        })
    })
}

/// Before policy for the bound NotebookEdit registration. KIA preflight is a
/// recorded design gap, so this only evaluates the explicit path grants.
pub fn notebook_edit_before(
    options: NotebookEditOptions,
    registration: Arc<OnceLock<ToolRegistrationReference>>,
) -> ToolBeforeEvaluator {
    before_evaluator(registration, move |input| {
        let options = options.clone();
        Box::pin(async move { crate::notebook::preflight(&options, input).await })
    })
}

type Preflight = Arc<dyn Fn(Arc<ToolPolicyInput>) -> ToolBeforeFuture + Send + Sync>;

fn before_evaluator(
    registration: Arc<OnceLock<ToolRegistrationReference>>,
    preflight: impl Fn(Arc<ToolPolicyInput>) -> ToolBeforeFuture + Send + Sync + 'static,
) -> ToolBeforeEvaluator {
    let preflight: Preflight = Arc::new(preflight);
    Arc::new(move |input: Arc<ToolPolicyInput>| {
        let preflight = preflight.clone();
        let registration = registration.clone();
        Box::pin(async move {
            // The definition is not registered yet, so no call can target it.
            let Some(expected) = registration.get() else {
                return Ok(PreToolDecision::Allow);
            };
            if input.registration().reference() != expected {
                return Ok(PreToolDecision::Allow);
            }
            preflight(input).await
        })
    })
}
