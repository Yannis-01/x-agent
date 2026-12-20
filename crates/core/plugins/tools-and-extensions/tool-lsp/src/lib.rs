//! `tool_lsp` L2 plugin: the `LSP` built-in tool.
//!
//! LSP is a semantic code-intelligence front end: definition, references,
//! hover, document and workspace symbols, implementation and call hierarchies.
//! The plugin owns the model-facing name, schema and result shaping. Language
//! servers themselves are supplied by a host-provided [`LanguageService`]; this
//! crate never starts a process, reads a file or interprets the protocol.
//!
//! Visibility is gated twice: the host decides at assembly whether the tool is
//! registered at all, and the service decides per turn whether a language
//! server is connected. An unconnected or missing server is a degraded result,
//! not an error.

mod descriptor;
mod lsp;
mod plugin;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use language_service_contracts::{
    CallEdge, CallHierarchyItem, Hover, LanguageFuture, LanguageService, LanguageServiceHandle,
    LspPosition, LspResult, Symbol, SymbolLocation,
};
pub use lsp::{
    LSP_DESCRIPTION, LSP_MAX_FILE_BYTES, LSP_SEARCH_HINT, LSP_TOOL_NAME, LspOperation, LspOptions,
};
pub use plugin::{
    Activation, Factory, LspConfig, LspPlugin, LspPluginError, NoGitignore, forward_file_edited,
};
