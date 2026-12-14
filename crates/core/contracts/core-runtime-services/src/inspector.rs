//! Process-level inspector switch published by the host CLI.
//!
//! The inspector is a developer-only HTTP UI. It starts only when the process was
//! launched with `--inspector <port>`; plugins read this optional service instead of
//! parsing process arguments themselves.

use cordis_rs::Service;

/// Inspector listener selection for this process.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InspectorConfig {
    /// Loopback port to listen on; `None` keeps the inspector disabled.
    pub port: Option<u16>,
}

impl InspectorConfig {
    /// Build a configuration from the CLI port.
    pub fn new(port: Option<u16>) -> Self {
        Self { port }
    }

    /// Whether the inspector should start for this process.
    pub fn is_enabled(&self) -> bool {
        self.port.is_some()
    }
}

/// Cordis service slot published once before business plugins start.
#[derive(Clone, Copy, Debug, Default)]
pub struct InspectorConfigService {
    config: InspectorConfig,
}

impl InspectorConfigService {
    /// Wrap the host's inspector selection.
    pub fn new(config: InspectorConfig) -> Self {
        Self { config }
    }

    /// The full selection.
    pub fn config(&self) -> InspectorConfig {
        self.config
    }

    /// The selected loopback port, when the inspector is enabled.
    pub fn port(&self) -> Option<u16> {
        self.config.port
    }
}

impl Service for InspectorConfigService {
    const NAME: &'static str = "codeagent.inspector.config";
}
