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
        let mut options = options.clone();
        Box::pin(async move {
            if input.is_required() {
                // The runtime freezes the session's working directory into the
                // call before rewrite. A relative path belongs to that session,
                // not to the directory the process was started from.
                if let Some(cwd) = input
                    .origin()
                    .workspace_id()
                    .map(|id| std::path::Path::new(id.as_str()))
                    .filter(|path| path.is_absolute())
                {
                    options.main_cwd = cwd.to_owned();
                }
                crate::lsp::rewrite(input.arguments().clone(), &options)
            } else {
                Ok(input.arguments().clone())
            }
        })
    })
}
