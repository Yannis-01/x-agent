//! Cordis adapter entry for the `tool_notebook` L2 plugin. The adapter installs
//! the matching rewrite producer on the shared Runtime, then registers the
//! definition. Directory authorization belongs to the permission module.

mod factory;
mod suite;

pub use factory::{Activation, Factory};
pub use suite::{NotebookEditConfig, NotebookEditPlugin, NotebookEditPluginError};

use crate::NotebookEditOptions;
use std::sync::Arc;
use tool_execution_contracts::{ToolInputRewriteInput, ToolInputRewriter};

/// Frozen effective NotebookEdit value for one bound definition. The
/// composition root installs this through the shared Runtime's input rewriter.
pub fn notebook_edit_rewriter(options: NotebookEditOptions) -> ToolInputRewriter {
    Arc::new(move |input: Arc<ToolInputRewriteInput>| {
        let mut options = options.clone();
        Box::pin(async move {
            if input.is_required() {
                if let Some(cwd) = input
                    .origin()
                    .workspace_id()
                    .map(|id| std::path::Path::new(id.as_str()))
                    .filter(|path| path.is_absolute())
                {
                    options.main_cwd = cwd.to_owned();
                }
                crate::notebook::rewrite(input.arguments().clone(), &options)
            } else {
                Ok(input.arguments().clone())
            }
        })
    })
}
