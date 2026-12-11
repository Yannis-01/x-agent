//! Cordis adapter entry for the `tool_lsp` L2 plugin. The composition root
//! installs the matching rewrite producer on the shared Runtime and passes its
//! exact receipt into the plugin configuration; the adapter only registers the
//! definition.

mod factory;
mod suite;

pub use factory::Activation;
pub use factory::Factory;
pub use suite::{LspConfig, LspPlugin, LspPluginError, NoGitignore, forward_file_edited};

use crate::lsp::LspOptions;
use std::sync::Arc;
use tool_execution_contracts::{ToolInputRewriteInput, ToolInputRewriter};

/// Frozen effective LSP value for one bound definition. The composition root
/// installs this through the shared Runtime's input rewriter.
pub fn lsp_rewriter(options: LspOptions) -> ToolInputRewriter {
    Arc::new(move |input: Arc<ToolInputRewriteInput>| {
        let options = options.clone();
        Box::pin(async move {
            if input.is_required() {
                crate::lsp::rewrite(input.arguments().clone(), &options)
            } else {
                Ok(input.arguments().clone())
            }
        })
    })
}
