//! Runtime configuration and path resolution for workspace memory.

use std::{
    fs,
    path::{Path, PathBuf},
};

/// Memory-related settings read from configuration/env.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemorySettings {
    /// Auto memory master switch.
    pub auto_memory_enabled: bool,
    /// Optional auto-memory directory override (supports `~`).
    pub auto_memory_directory: Option<String>,
    /// Whether the User layer is enabled.
    pub user_settings_enabled: bool,
    /// Whether the Additional assets layer is enabled.
    pub additional_settings_enabled: bool,
    /// Whether the Project layer is enabled.
    pub project_settings_enabled: bool,
    /// Whether the Local layer is enabled.
    pub local_settings_enabled: bool,
    /// Feature flag `memory_layer_filter` (default true).
    pub memory_layer_filter: bool,
    /// Include conditional rules in listing.
    pub include_conditional: bool,
    /// Whether project/local config approved `@include external` for this directory.
    pub include_external: bool,
}

impl Default for MemorySettings {
    fn default() -> Self {
        Self {
            auto_memory_enabled: true,
            auto_memory_directory: None,
            user_settings_enabled: true,
            additional_settings_enabled: true,
            project_settings_enabled: true,
            local_settings_enabled: true,
            memory_layer_filter: true,
            include_conditional: true,
            include_external: false,
        }
    }
}

/// Per-request settings snapshot resolved for one workspace directory.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DirectorySettingsSnapshot {
    /// Merged effective settings for the directory.
    pub settings: MemorySettings,
    /// Additional directories contributed by settings for the directory.
    pub additional_directories: Vec<PathBuf>,
}

/// Workspace memory runtime configuration. `None` fields resolve from the
/// environment and host home directory.
#[derive(Debug, Clone, Default)]
pub struct MemoryWorkspaceConfig {
    /// Home directory override.
    pub home_dir: Option<PathBuf>,
    /// Memory base directory override.
    pub memory_base: Option<PathBuf>,
    /// Whether `memory_base` represents a REMOTE mount point.
    pub remote_memory_base: bool,
    /// Auto-memory directory override (tests/config).
    pub auto_memory_dir: Option<PathBuf>,
    /// Managed memory directory override.
    pub managed_dir: Option<PathBuf>,
    /// Additional directories supplied by `--add-dir` or settings.
    pub additional_directories: Vec<PathBuf>,
    /// Additional assets directory override.
    pub additional_assets_dir: Option<PathBuf>,
    /// Whether external `@include` is approved for this request.
    pub include_external: bool,
    /// Parsed memory settings.
    pub settings: MemorySettings,
}

impl MemoryWorkspaceConfig {
    /// Apply a per-directory settings snapshot without mutating shared config.
    pub fn with_snapshot(&self, snapshot: &DirectorySettingsSnapshot) -> Self {
        let mut config = self.clone();
        config.settings = snapshot.settings.clone();
        config.additional_directories = snapshot.additional_directories.clone();
        config
    }

    /// Resolve the user home directory.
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

    /// Persistent memory base (`CODEAGENT3_REMOTE_MEMORY_DIR`, explicit config or `~/.cac`).
    pub fn memory_base(&self) -> PathBuf {
        self.memory_base
            .clone()
            .or_else(|| {
                crate::memory_workspace::env_access::var("CODEAGENT3_REMOTE_MEMORY_DIR")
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

    /// Auto memory master switch following the design priority chain.
    pub fn auto_memory_enabled(&self) -> bool {
        if crate::memory_workspace::env_access::is_truthy("CODEAGENT3_DISABLE_AUTO_MEMORY")
            || crate::memory_workspace::env_access::is_truthy("CODEAGENT3_SIMPLE")
        {
            return false;
        }
        if crate::memory_workspace::env_access::is_truthy("CODEAGENT3_REMOTE")
            && crate::memory_workspace::env_access::var("CODEAGENT3_REMOTE_MEMORY_DIR").is_none()
        {
            return false;
        }
        self.settings.auto_memory_enabled
    }

    /// Resolve the auto memory directory for a request directory.
    pub fn auto_memory_dir(&self, directory: &str) -> PathBuf {
        if let Some(override_dir) =
            crate::memory_workspace::env_access::var("CODEAGENT3_MEMORY_DIR_OVERRIDE")
        {
            return PathBuf::from(override_dir);
        }
        if let Some(override_dir) = &self.auto_memory_dir {
            return override_dir.clone();
        }
        if let Some(settings_dir) = self
            .settings
            .auto_memory_directory
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            return expand_tilde(settings_dir, &self.home_dir());
        }
        let root = canonical_git_root(Path::new(directory));
        self.memory_base()
            .join("projects")
            .join(sanitize_path(&root))
            .join("memory")
    }

    /// Additional memory assets directory.
    pub fn additional_assets_dir(&self) -> Option<PathBuf> {
        self.additional_assets_dir.clone().or_else(|| {
            crate::memory_workspace::env_access::var("CODEAGENT3_ADDITIONAL_ASSETS_DIR")
                .map(PathBuf::from)
        })
    }

    /// Whether additional directory AGENTS.md discovery is enabled.
    pub fn additional_directories_enabled(&self) -> bool {
        crate::memory_workspace::env_access::env_bool("CODEAGENT3_ADDITIONAL_DIRECTORIES_AGENTS_MD")
            .unwrap_or(!self.additional_directories.is_empty())
    }

    /// Project root containing the first ancestor `.cac` directory, or git root/directory.
    pub fn project_root(&self, directory: &str) -> PathBuf {
        let start = absolute_directory(Path::new(directory));
        let configured_home = self.home_dir();
        let process_home = std::env::home_dir().unwrap_or_default();
        for ancestor in start.ancestors() {
            if ancestor == configured_home
                || (!process_home.as_os_str().is_empty() && ancestor == process_home)
            {
                break;
            }
            if ancestor.join(".cac").is_dir() {
                return ancestor.to_path_buf();
            }
        }
        let (git_root, _) = git_roots(&start);
        git_root.unwrap_or(start)
    }

    /// Project configuration directory (`.cac`) for a request directory.
    pub fn project_config_dir(&self, directory: &str) -> PathBuf {
        self.project_root(directory).join(".cac")
    }
}

pub(crate) fn absolute_directory(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
    };
    fs::canonicalize(&absolute)
        .map(strip_verbatim)
        .unwrap_or(absolute)
}

fn strip_verbatim(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(rest.to_string());
        }
    }
    path
}

/// Expand a leading `~` against the resolved home directory.
pub fn expand_tilde(value: &str, home: &Path) -> PathBuf {
    if value == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = value
        .strip_prefix("~/")
        .or_else(|| value.strip_prefix("~\\"))
    {
        return home.join(rest);
    }
    PathBuf::from(value)
}

/// Sanitize a path into a single project directory segment.
pub fn sanitize_path(path: &Path) -> String {
    let mut sanitized: String = path
        .to_string_lossy()
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') {
                char::from(byte)
            } else {
                '-'
            }
        })
        .collect();
    if sanitized.is_empty() {
        sanitized.push('-');
    }
    sanitized
}

/// Resolve `(git_root, canonical_git_root)` for a directory.
pub fn git_roots(directory: &Path) -> (Option<PathBuf>, PathBuf) {
    let start = absolute_directory(directory);
    let fallback = start.clone();
    for ancestor in start.ancestors() {
        let dot_git = ancestor.join(".git");
        if dot_git.is_dir() {
            return (Some(ancestor.to_path_buf()), ancestor.to_path_buf());
        }
        if dot_git.is_file() {
            if let Ok(text) = fs::read_to_string(&dot_git)
                && let Some(gitdir) = text
                    .lines()
                    .find_map(|line| line.trim().strip_prefix("gitdir:"))
                    .map(str::trim)
            {
                let gitdir_path = expand_gitdir(ancestor, gitdir);
                let canonical = canonical_root_from_gitdir(&gitdir_path)
                    .unwrap_or_else(|| ancestor.to_path_buf());
                return (Some(ancestor.to_path_buf()), canonical);
            }
            return (Some(ancestor.to_path_buf()), ancestor.to_path_buf());
        }
    }
    (None, fallback)
}

fn expand_gitdir(root: &Path, gitdir: &str) -> PathBuf {
    let path = PathBuf::from(gitdir);
    if path.is_absolute() {
        path
    } else {
        root.join(path)
    }
}

fn canonical_root_from_gitdir(gitdir: &Path) -> Option<PathBuf> {
    for ancestor in gitdir.ancestors() {
        if ancestor.file_name().and_then(|name| name.to_str()) == Some(".git") {
            return ancestor.parent().map(Path::to_path_buf);
        }
    }
    None
}

/// Canonical git root, falling back to the canonical directory when outside git.
pub fn canonical_git_root(directory: &Path) -> PathBuf {
    git_roots(directory).1
}
