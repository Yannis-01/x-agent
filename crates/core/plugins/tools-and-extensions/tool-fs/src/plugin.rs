//! Cordis adapters for the file tools. The composition root installs the
//! matching rewrite/before producers on the shared Runtime (see
//! [`read_utf8_rewriter`] and [`read_utf8_before`]) and passes their receipts
//! into each plugin's configuration; the adapters only register definitions.

mod edit;
mod file_registration;
mod read_utf8;
mod suite;
mod write;

pub use edit::{EditConfig, EditPlugin, EditPluginError};
pub use read_utf8::{ReadUtf8Config, ReadUtf8Plugin, ReadUtf8PluginError};
pub use suite::{ToolFsConfig, ToolFsPlugin, ToolFsPluginError};
pub use write::{WriteConfig, WritePlugin, WritePluginError};

use crate::{ReadUtf8Options, WriteOptions, kia_files::KiaFileInterceptor};
use cordis_plugin_sdk::GenerationCancellation;
use std::sync::{Arc, OnceLock};
use tool_execution_contracts::{
    PreToolDecision, ToolBeforeEvaluator, ToolBeforeFuture, ToolInputRewriteInput,
    ToolInputRewriter, ToolPolicyInput, ToolRegistrationReference,
};

/// Bind requests before normalization. Registration options are shared across sessions.
fn file_rewriter<O: Clone + Send + Sync + 'static>(
    options: O,
    directory: fn(&mut O) -> &mut std::path::PathBuf,
    rewrite: fn(
        serde_json::Value,
        &O,
    ) -> Result<serde_json::Value, tool_execution_contracts::ToolRuntimeError>,
) -> ToolInputRewriter {
    Arc::new(move |input: Arc<ToolInputRewriteInput>| {
        let mut options = options.clone();
        Box::pin(async move {
            if !input.is_required() {
                return Ok(input.arguments().clone());
            }
            if let Some(cwd) = crate::file_workflow::session_cwd(input.origin()) {
                cwd.clone_into(directory(&mut options));
            }
            rewrite(input.arguments().clone(), &options)
        })
    })
}

pub fn read_utf8_rewriter(options: ReadUtf8Options) -> ToolInputRewriter {
    file_rewriter(options, |o| &mut o.main_cwd, crate::read_utf8::rewrite)
}

pub fn write_rewriter(options: WriteOptions) -> ToolInputRewriter {
    file_rewriter(options, |o| &mut o.main_cwd, crate::write::rewrite)
}

pub fn edit_rewriter(options: WriteOptions) -> ToolInputRewriter {
    file_rewriter(options, |o| &mut o.main_cwd, crate::edit::rewrite)
}

/// Before policy for the bound `Read` registration. The owner is the installing
/// plugin generation's cancellation, so teardown withdraws in-flight checks.
pub fn read_utf8_before(
    options: ReadUtf8Options,
    kia: Arc<dyn KiaFileInterceptor>,
    owner: GenerationCancellation,
    registration: Arc<OnceLock<ToolRegistrationReference>>,
) -> ToolBeforeEvaluator {
    before_evaluator(registration, move |input| {
        let (options, kia, owner) = (options.clone(), kia.clone(), owner.clone());
        Box::pin(async move { crate::read_utf8::preflight(&options, &kia, owner, input).await })
    })
}

/// Before policy for the bound `Write` registration.
pub fn write_before(
    options: WriteOptions,
    kia: Arc<dyn KiaFileInterceptor>,
    owner: GenerationCancellation,
    registration: Arc<OnceLock<ToolRegistrationReference>>,
) -> ToolBeforeEvaluator {
    before_evaluator(registration, move |input| {
        let (options, kia, owner) = (options.clone(), kia.clone(), owner.clone());
        Box::pin(async move { crate::write::preflight(&options, &kia, owner, input).await })
    })
}

/// Before policy for the bound `Edit` registration.
pub fn edit_before(
    options: WriteOptions,
    kia: Arc<dyn KiaFileInterceptor>,
    owner: GenerationCancellation,
    registration: Arc<OnceLock<ToolRegistrationReference>>,
) -> ToolBeforeEvaluator {
    before_evaluator(registration, move |input| {
        let (options, kia, owner) = (options.clone(), kia.clone(), owner.clone());
        Box::pin(async move { crate::edit::preflight(&options, &kia, owner, input).await })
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
