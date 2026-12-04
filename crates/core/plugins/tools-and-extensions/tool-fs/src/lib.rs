//! CodeAgent file tools: text Read, atomic Write and version-checked Edit.
//!
//! Each tool registers one definition on the shared [`tool_execution_contracts::ToolRuntimeService`]
//! through its Cordis adapter. Path normalization, KIA interception and the
//! explicit read/write grants are evaluated before any filesystem operation;
//! the canonical FS provider owns all I/O. The composition root installs the
//! matching rewrite and before producers and passes their receipts into the
//! plugin configuration.

mod descriptor;
mod edit;
mod file_workflow;
mod kia_files;
mod plugin;
mod read_utf8;
mod write;

pub use edit::EDIT_TOOL_NAME;
pub use file_workflow::{ReadPathGrants, ReadUtf8Options, WriteOptions, WritePathGrants};
pub use kia_files::{
    KIA_FILE_DENY_MESSAGE, KiaFileDecision, KiaFileInterceptor, KiaFileMatch, KiaFileVerdict,
    KiaFilesError, KiaFilesFuture, KiaFilesRequest,
};
pub use plugin::{
    EditConfig, EditPlugin, EditPluginError, ReadUtf8Config, ReadUtf8Plugin, ReadUtf8PluginError,
    ToolFsConfig, ToolFsPlugin, ToolFsPluginError, WriteConfig, WritePlugin, WritePluginError,
    edit_before, edit_rewriter, read_utf8_before, read_utf8_rewriter, write_before, write_rewriter,
};
pub use read_utf8::{READ_BYTE_LIMIT, READ_DEFAULT_LINES, READ_TOOL_NAME};
pub use write::WRITE_TOOL_NAME;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};

#[cfg(test)]
#[path = "../tests/unit/file_tools.rs"]
mod file_tools_tests;
