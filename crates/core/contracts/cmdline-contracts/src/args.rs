use std::{ffi::OsString, sync::Arc};

use cordis_plugin_sdk::Service;

/// Immutable process arguments in their original order.
pub struct CmdlineArgs(Arc<[OsString]>);

impl CmdlineArgs {
    /// Take ownership of the arguments following the executable name.
    pub fn new(args: Vec<OsString>) -> Self {
        Self(args.into())
    }

    /// Access the original OS argument values.
    pub fn as_slice(&self) -> &[OsString] {
        &self.0
    }
}

impl Service for CmdlineArgs {
    const NAME: &'static str = "cmdline.args";
}
