//! Runtime configuration for agent memory.

use std::path::PathBuf;

/// Agent memory configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryAgentsConfig {
    /// Home directory override.
    pub home_dir: Option<PathBuf>,
    /// Memory base directory override.
    pub memory_base: Option<PathBuf>,
    /// Whether REMOTE mount mode is active.
    pub remote_memory_base: bool,
    /// Auto-memory master switch from settings.
    pub auto_memory_enabled: bool,
    /// Whether non-user `@include external` is allowed.
    pub include_external: bool,
}

impl Default for MemoryAgentsConfig {
    fn default() -> Self {
        Self {
            home_dir: None,
            memory_base: None,
            remote_memory_base: false,
            auto_memory_enabled: true,
            include_external: false,
        }
    }
}

impl MemoryAgentsConfig {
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
                crate::memory_agents::env_access::var("CODEAGENT3_REMOTE_MEMORY_DIR")
                    .map(PathBuf::from)
            })
            .unwrap_or_else(|| self.user_dir())
    }

    /// Whether REMOTE mount mode is active for local scope.
    pub fn is_remote(&self) -> bool {
        self.remote_memory_base
            || crate::memory_agents::env_access::var("CODEAGENT3_REMOTE_MEMORY_DIR").is_some()
    }

    /// Auto-memory switch following the environment priority chain.
    pub fn auto_memory_enabled(&self) -> bool {
        if crate::memory_agents::env_access::is_truthy("CODEAGENT3_DISABLE_AUTO_MEMORY")
            || crate::memory_agents::env_access::is_truthy("CODEAGENT3_SIMPLE")
        {
            return false;
        }
        if crate::memory_agents::env_access::is_truthy("CODEAGENT3_REMOTE")
            && crate::memory_agents::env_access::var("CODEAGENT3_REMOTE_MEMORY_DIR").is_none()
        {
            return false;
        }
        self.auto_memory_enabled
    }
}

/// Resolve the effective agent memory config from settings and environment.
///
/// Environment disables always win over `autoMemoryEnabled` from settings.
pub fn resolve_agents_config(
    base: &MemoryAgentsConfig,
    auto_memory_setting: Option<bool>,
    env_disabled: bool,
) -> MemoryAgentsConfig {
    let mut resolved = base.clone();
    if let Some(value) = auto_memory_setting {
        resolved.auto_memory_enabled = value;
    }
    if env_disabled {
        resolved.auto_memory_enabled = false;
    }
    resolved
}
