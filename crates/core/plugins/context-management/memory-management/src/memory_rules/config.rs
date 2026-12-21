//! Configuration for rule memory discovery.

use std::path::PathBuf;

/// Rule memory configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryRulesConfig {
    /// Home directory override.
    pub home_dir: Option<PathBuf>,
    /// Whether user-level rules are enabled.
    pub user_settings_enabled: bool,
}

impl Default for MemoryRulesConfig {
    fn default() -> Self {
        Self {
            home_dir: None,
            user_settings_enabled: true,
        }
    }
}

impl MemoryRulesConfig {
    /// Resolve the home directory.
    pub fn home_dir(&self) -> PathBuf {
        self.home_dir
            .clone()
            .or_else(std::env::home_dir)
            .unwrap_or_default()
    }

    /// User configuration directory.
    pub fn user_dir(&self) -> PathBuf {
        self.home_dir().join(".cac")
    }
}
