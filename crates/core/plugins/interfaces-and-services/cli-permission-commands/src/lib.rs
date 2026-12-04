//! The `permission` commands: available modes and the rules kept in configuration files.
#![warn(missing_docs)]

mod descriptor;
mod plugin;
mod port;

pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory, PermissionCommandGroupPlugin, PermissionHostPlugin};
pub use port::{
    Behavior, ModeInfo, PermissionBackend, PermissionReply, PermissionRequest, PermissionRun,
    PermissionService, RuleItem, RuleOrigin, RuleRef,
};
