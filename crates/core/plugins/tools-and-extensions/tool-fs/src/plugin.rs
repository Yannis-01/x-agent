//! Cordis adapters for the file tools. The composition root installs the
//! matching rewrite/before producers on the shared Runtime (see
//! [`read_utf8_rewriter`] and [`read_utf8_before`]) and passes their receipts
//! into each plugin's configuration; the adapters only register definitions.

mod edit;
mod file_registration;
pub(crate) mod read_registry;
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

/// Frozen effective Read value for one bound definition. The composition root
/// installs this through the shared Runtime's input rewriter.
pub fn read_utf8_rewriter(options: ReadUtf8Options) -> ToolInputRewriter {
    Arc::new(move |input: Arc<ToolInputRewriteInput>| {
        let options = options.clone();
        Box::pin(async move {
            if input.is_required() {
                crate::read_utf8::rewrite(input.arguments().clone(), &options)
            } else {
                Ok(input.arguments().clone())
            }
        })
    })
}

/// Frozen effective Write value for one bound definition.
pub fn write_rewriter(options: WriteOptions) -> ToolInputRewriter {
    Arc::new(move |input: Arc<ToolInputRewriteInput>| {
        let options = options.clone();
        Box::pin(async move {
            if input.is_required() {
                crate::write::rewrite(input.arguments().clone(), &options)
            } else {
                Ok(input.arguments().clone())
            }
        })
    })
}

/// Frozen effective Edit value for one bound definition.
pub fn edit_rewriter(options: WriteOptions) -> ToolInputRewriter {
    Arc::new(move |input: Arc<ToolInputRewriteInput>| {
        let options = options.clone();
        Box::pin(async move {
            if input.is_required() {
                crate::edit::rewrite(input.arguments().clone(), &options)
            } else {
                Ok(input.arguments().clone())
            }
        })
    })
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
