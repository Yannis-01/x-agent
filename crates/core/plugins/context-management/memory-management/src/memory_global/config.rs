//! Runtime configuration for global memory discovery.

use std::path::PathBuf;

/// Global memory configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryGlobalConfig {
    /// Home directory override.
    pub home_dir: Option<PathBuf>,
    /// Memory base override.
    pub memory_base: Option<PathBuf>,
    /// Managed memory directory override.
    pub managed_dir: Option<PathBuf>,
    /// Whether non-user `@include external` references are allowed.
    pub include_external: bool,
    /// Whether the User layer is enabled.
    pub user_settings_enabled: bool,
}

impl Default for MemoryGlobalConfig {
    fn default() -> Self {
        Self {
            home_dir: None,
            memory_base: None,
            managed_dir: None,
            include_external: false,
            user_settings_enabled: true,
        }
    }
}

impl MemoryGlobalConfig {
    /// Configuration with all layers enabled and fail-closed external includes.
    pub fn enabled() -> Self {
        Self::default()
    }

    /// Resolve the home directory.
    pub fn home_dir(&self) -> PathBuf {
        self.home_dir
            .clone()
            .or_else(std::env::home_dir)
            .unwrap_or_default()
    }

    /// User configuration directory (`~/.cac`).
    pub fn user_dir(&self) -> PathBuf {
        self.home_dir().join(".cac")
    }

    /// Persistent memory base directory.
    pub fn memory_base(&self) -> PathBuf {
        self.memory_base
            .clone()
            .or_else(|| {
                crate::memory_global::env_access::var("CODEAGENT3_REMOTE_MEMORY_DIR")
                    .map(PathBuf::from)
            })
            .unwrap_or_else(|| self.user_dir())
    }

    /// Managed memory directory.
    pub fn managed_dir(&self) -> PathBuf {
        self.managed_dir
            .clone()
            .unwrap_or_else(|| self.memory_base().join("managed"))
    }
}
