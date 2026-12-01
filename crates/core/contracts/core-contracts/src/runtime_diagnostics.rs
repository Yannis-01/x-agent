//! Read-only diagnostics and CLI command identities.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CoreFiberHealth {
    pub active_fibers: usize,
    pub pending_fibers: usize,
    pub transitioning_fibers: usize,
    pub unavailable_fibers: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoreCliCommand {
    BuiltinPersistence,
    BuiltinPlugin,
    InstallPlugin,
    RevokePlugin,
    ConfirmSessionRecovery,
    PluginStateInit,
    ServiceDefinition,
    Service,
    Serve,
}
