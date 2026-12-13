//! The default product command that launches the terminal client.
#![warn(missing_docs)]

mod descriptor;
mod plugin;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{
    COMMAND_ID, Factory, LocalCoreMode, LocalTuiHost, TerminalClient, TuiCommandGroupPlugin,
    implicit_tui_is_missing,
};

mod env_access;
