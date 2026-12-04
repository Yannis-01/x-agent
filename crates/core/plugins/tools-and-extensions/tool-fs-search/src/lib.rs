//! Filename search (Glob) and regular-expression content search (Grep) tools.
//!
//! Each tool registers one definition on the shared
//! [`tool_execution_contracts::ToolRuntimeService`] through its Cordis
//! adapter. Queries consume the shared Subprocess port and wait for the real
//! engine's resource receipt; no process is created directly. The composition
//! root installs the matching rewrite producers (see [`glob_rewriter`] and
//! [`grep_rewriter`]) on the shared Runtime and passes their receipts into the
//! plugin configuration. KIA file interception is a crate-local port injected
//! through the configuration; the real provider is owned by the base-service
//! side.

mod descriptor;
mod glob;
mod grep;
mod kia_files;
mod plugin;
mod search;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use glob::{GLOB_RESULT_LIMIT, GLOB_TOOL_NAME, GlobOptions};
pub use grep::tool::GREP_TOOL_NAME;
pub use grep::{
    GrepEngine, GrepEngineOptions, GrepEngineOutput, GrepFileCount, GrepLine, GrepMode, GrepPage,
    GrepQuery,
};
pub use kia_files::{
    KIA_FILE_DENY_MESSAGE, KiaFileDecision, KiaFileInterceptor, KiaFileMatch, KiaFileVerdict,
    KiaFilesError, KiaFilesFuture, KiaFilesRequest,
};
pub use plugin::Factory;
pub use plugin::{
    GlobConfig, GlobPlugin, GlobPluginError, GrepConfig, GrepPlugin, GrepPluginError,
    ToolFsSearchConfig, ToolFsSearchPlugin, ToolFsSearchPluginError, glob_rewriter, grep_rewriter,
};
