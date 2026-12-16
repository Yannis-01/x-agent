//! Contracts for compile-time Rust plugins and runtime external plugin manifests.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Errors returned by installer plugins or the core engine.
#[derive(Debug, Error)]
pub enum InstallerError {
    #[error("environment check failed: {0}")]
    EnvCheckFailed(String),
    #[error("invalid install path: {0}")]
    InvalidPath(String),
    #[error("elevation required for selected scope or directory")]
    ElevationRequired,
    #[error("payload verification failed: {0}")]
    PayloadVerification(String),
    #[error("plugin `{plugin_id}` failed: {message}")]
    PluginFailed { plugin_id: String, message: String },
    #[error("system integration failed: {0}")]
    IntegrationFailed(String),
    #[error("uninstall failed: {0}")]
    UninstallFailed(String),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, InstallerError>;

/// Localized section in the software license modal.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LicenseSection {
    pub title_zh: String,
    pub title_en: String,
    pub body_zh: String,
    pub body_en: String,
}

/// Product branding and default layout metadata injected into UI and engine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProductBranding {
    pub app_name: String,
    pub product_id: String,
    pub version: String,
    pub build_label_zh: String,
    pub build_label_en: String,
    pub tagline_zh: String,
    pub tagline_en: String,
    pub publisher: String,
    pub license_title_zh: String,
    pub license_title_en: String,
    pub license_sections: Vec<LicenseSection>,
    pub default_user_install_subpath: String,
    pub default_all_users_install_subpath: String,
    pub default_data_subpath: String,
    pub core_executable_rel_path: String,
    pub tui_executable_rel_path: String,
    pub core_size_mb: f64,
    pub core_component_name_zh: String,
    pub core_component_name_en: String,
    pub core_component_desc_zh: String,
    pub core_component_desc_en: String,
    pub runtime_badge_label: String,
    pub ecosystem_badge_zh: String,
    pub ecosystem_badge_en: String,
    #[serde(default = "default_env_subtitle_zh")]
    pub env_check_subtitle_zh: String,
    #[serde(default = "default_env_subtitle_en")]
    pub env_check_subtitle_en: String,
    #[serde(default = "default_install_dir_env_var")]
    pub install_dir_env_var: String,
}

fn default_env_subtitle_zh() -> String {
    "自动核验本机系统环境、运行时依赖与扩展插件前置条件。".to_string()
}

fn default_env_subtitle_en() -> String {
    "Automatically verifies system requirements, runtime dependencies, and plugin prerequisites.".to_string()
}

fn default_install_dir_env_var() -> String {
    "CLI_INSTALL_DIR".to_string()
}

impl Default for ProductBranding {
    fn default() -> Self {
        let is_win = cfg!(windows);
        let ver = env!("CARGO_PKG_VERSION");
        let arch = std::env::consts::ARCH;
        Self {
            app_name: "CodeAgent".to_string(),
            product_id: "CodeAgent".to_string(),
            version: ver.to_string(),
            build_label_zh: if is_win {
                format!("v{ver} · Windows 64 位原生构建")
            } else {
                format!("v{ver} · Linux ({arch}) 原生构建")
            },
            build_label_en: if is_win {
                format!("v{ver} · Windows 64-bit native build")
            } else {
                format!("v{ver} · Linux ({arch}) native build")
            },
            tagline_zh: "面向开发者的本地智能编程助手，原生 Rust CLI & TUI，轻量高效、本地优先。".to_string(),
            tagline_en: "Local-first AI coding assistant for developers, built as a fast native Rust CLI & TUI.".to_string(),
            publisher: "CodeAgent".to_string(),
            license_title_zh: "CodeAgent 软件许可协议".to_string(),
            license_title_en: "CodeAgent Software License Agreement".to_string(),
            license_sections: vec![
                LicenseSection {
                    title_zh: "1. 本地运行与数据隐私：".to_string(),
                    title_en: "1. Local execution and data privacy. ".to_string(),
                    body_zh: "CodeAgent 默认在您的本地设备运行命令行内核 (CLI)、终端界面 (TUI) 与工具链，未经您的明确配置，不会将本地源代码上传至任何第三方服务器。".to_string(),
                    body_en: "By default, CodeAgent runs its CLI engine, interactive TUI, and toolchain locally on your device. It does not upload local source code to third-party servers unless you explicitly configure it to do so.".to_string(),
                },
                LicenseSection {
                    title_zh: "2. 授权范围：".to_string(),
                    title_en: "2. Scope of the license. ".to_string(),
                    body_zh: format!("您可在个人或企业开发环境中安装与使用 CodeAgent v{ver} 及其内置组件，不得对安装包进行恶意篡改或未授权二次打包分发。"),
                    body_en: format!("You may install and use CodeAgent v{ver} and its bundled components in personal or enterprise development environments. You may not maliciously tamper with the installer or repackage it for unauthorized redistribution."),
                },
                LicenseSection {
                    title_zh: "3. 配置目录与卸载说明：".to_string(),
                    title_en: "3. Configuration and uninstallation. ".to_string(),
                    body_zh: if is_win {
                        "用户配置、MCP 服务与技能资产默认保存在 %USERPROFILE%\\.cac 目录中；卸载程序默认保留该配置目录，您可在卸载确认页按需勾选清理。".to_string()
                    } else {
                        "用户配置、MCP 服务与技能资产默认保存在 ~/.cac 目录中；卸载程序默认保留该配置目录，您可在卸载确认时按需选择清理。".to_string()
                    },
                    body_en: if is_win {
                        "User settings, MCP servers, and skill assets are stored in %USERPROFILE%\\.cac by default. Uninstalling preserves this configuration folder unless you choose to remove it.".to_string()
                    } else {
                        "User settings, MCP servers, and skill assets are stored in ~/.cac by default. Uninstalling preserves this configuration directory unless you choose to remove it.".to_string()
                    },
                },
            ],
            default_user_install_subpath: "CodeAgentCLI".to_string(),
            default_all_users_install_subpath: "CodeAgentCLI".to_string(),
            default_data_subpath: ".cac".to_string(),
            core_executable_rel_path: if is_win {
                "bin\\codeagent.exe".to_string()
            } else {
                "bin/codeagent".to_string()
            },
            tui_executable_rel_path: if is_win {
                "bin\\tui\\codeagent-tui.exe".to_string()
            } else {
                "bin/tui/codeagent-tui".to_string()
            },
            core_size_mb: 42.8,
            core_component_name_zh: "CodeAgent 核心程序".to_string(),
            core_component_name_en: "CodeAgent Core".to_string(),
            core_component_desc_zh: "包含 codeagent 命令行内核、交互式终端界面 (TUI) 与本地运行时".to_string(),
            core_component_desc_en: "Core CLI engine (codeagent), interactive TUI, and local runtime".to_string(),
            runtime_badge_label: "CLI + TUI".to_string(),
            ecosystem_badge_zh: "MCP / Skills".to_string(),
            ecosystem_badge_en: "MCP / Skills".to_string(),
            env_check_subtitle_zh: default_env_subtitle_zh(),
            env_check_subtitle_en: default_env_subtitle_en(),
            install_dir_env_var: default_install_dir_env_var(),
        }
    }
}

/// Outcome status of a single environment check item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EnvCheckStatus {
    Pass,
    Warn,
    Fail,
}

/// Single system environment check item displayed in Step 2.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvCheckItem {
    pub key: String,
    pub label_zh: String,
    pub label_en: String,
    pub detail_zh: String,
    pub detail_en: String,
    pub badge_zh: String,
    pub badge_en: String,
    pub status: EnvCheckStatus,
    pub required: bool,
}

/// Installable component specification contributed by a plugin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComponentSpec {
    pub id: String,
    pub name_zh: String,
    pub name_en: String,
    pub desc_zh: String,
    pub desc_en: String,
    pub size_mb: f64,
    pub required: bool,
    pub default_selected: bool,
    /// Relative path inside the payload directory (e.g. `core.zip` or `components/browser.zip`).
    pub payload_path: Option<String>,
    pub source_plugin_id: String,
    #[serde(default)]
    pub env_vars: BTreeMap<String, String>,
}

/// Installation scope selected in Step 5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallScope {
    CurrentUser,
    AllUsers,
}

impl Default for InstallScope {
    fn default() -> Self {
        Self::CurrentUser
    }
}

/// Complete installation configuration submitted from the UI or CLI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallOptions {
    pub install_dir: PathBuf,
    pub data_dir: PathBuf,
    pub scope: InstallScope,
    pub selected_components: Vec<String>,
    pub desktop_shortcut: bool,
    pub add_to_path: bool,
    pub auto_start: bool,
    pub upgrade: bool,
    pub silent: bool,
    pub register_uninstaller: bool,
}

/// Severity level for install progress log lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

/// Progress update emitted during Step 6 or silent CLI installation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallProgressEvent {
    pub percent: u8,
    pub stage_zh: String,
    pub stage_en: String,
    pub time: String,
    pub log_zh: String,
    pub log_en: String,
    pub level: LogLevel,
}

/// Free disk space and writability probe for a candidate directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskSpaceInfo {
    pub path: String,
    pub drive: String,
    pub free_bytes: u64,
    pub free_gb: f64,
    pub valid: bool,
    pub writable: bool,
    pub requires_elevation: bool,
    pub error_zh: Option<String>,
    pub error_en: Option<String>,
}

/// Receipt persisted at `<install_dir>/install-receipt.json` for uninstall and upgrade tracking.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledReceipt {
    pub product_id: String,
    pub version: String,
    pub installed_at: String,
    pub scope: InstallScope,
    pub install_dir: PathBuf,
    pub data_dir: PathBuf,
    pub components: Vec<String>,
    pub created_shortcut_path: Option<PathBuf>,
    #[serde(default)]
    pub created_start_menu_shortcut: Option<PathBuf>,
    pub added_to_path_dir: Option<PathBuf>,
    #[serde(default)]
    pub configured_env_vars: Vec<(String, String)>,
    pub auto_start_name: Option<String>,
    pub uninstall_registry_key: Option<String>,
    pub installed_files: Vec<String>,
    #[serde(default)]
    pub profile_id: Option<String>,
    #[serde(default)]
    pub created_symlinks: Vec<PathBuf>,
    #[serde(default)]
    pub modified_shell_files: Vec<PathBuf>,
}

/// Summary of an existing installation detected on this machine, used to prefill upgrade/reinstall UI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreviousInstallInfo {
    pub version: String,
    pub scope: InstallScope,
    pub install_dir: PathBuf,
    pub data_dir: PathBuf,
    pub components: Vec<String>,
    pub desktop_shortcut: bool,
    pub add_to_path: bool,
    pub auto_start: bool,
}

/// Receiver for progress events during transactional install.
pub trait ProgressSink: Send + Sync {
    fn emit(&self, event: InstallProgressEvent);
}

/// Shared immutable context passed to every plugin hook.
pub struct PluginContext<'a> {
    pub options: &'a InstallOptions,
    pub payload_dir: &'a Path,
    pub branding: &'a ProductBranding,
    pub progress: &'a dyn ProgressSink,
}

impl<'a> PluginContext<'a> {
    /// Emits a localized log line at the current percentage.
    pub fn log_info(
        &self,
        percent: u8,
        stage_zh: impl Into<String>,
        stage_en: impl Into<String>,
        log_zh: impl Into<String>,
        log_en: impl Into<String>,
    ) {
        self.progress.emit(InstallProgressEvent {
            percent,
            stage_zh: stage_zh.into(),
            stage_en: stage_en.into(),
            time: current_hhmmss(),
            log_zh: log_zh.into(),
            log_en: log_en.into(),
            level: LogLevel::Info,
        });
    }
}

/// Compile-time extensible plugin trait.
///
/// Plugins can contribute installable components, environment checks, and
/// lifecycle hooks across install, rollback, and uninstall phases.
pub trait InstallerPlugin: Send + Sync {
    /// Unique identifier for this plugin (e.g. `"codeagent.core"`).
    fn id(&self) -> &str;

    /// Human-readable display name.
    fn display_name(&self) -> &str;

    /// Ordering priority (lower values execute and display earlier).
    fn priority(&self) -> i32 {
        100
    }

    /// Components exposed by this plugin.
    fn components(&self) -> Vec<ComponentSpec> {
        Vec::new()
    }

    /// Additional environment checks run in Step 2.
    fn env_checks(&self, _install_dir: &Path) -> Vec<EnvCheckItem> {
        Vec::new()
    }

    /// Hook invoked before extracting core/component payloads.
    fn before_install(&self, _ctx: &PluginContext<'_>) -> Result<()> {
        Ok(())
    }

    /// Hook invoked to install a specific component owned by this plugin.
    /// Returns relative installed file paths (relative to `install_dir`).
    fn install_component(
        &self,
        _component_id: &str,
        _ctx: &PluginContext<'_>,
    ) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    /// Hook invoked after all components and system integrations succeed.
    fn after_install(&self, _ctx: &PluginContext<'_>, _receipt: &InstalledReceipt) -> Result<()> {
        Ok(())
    }

    /// Hook invoked before removing files during uninstall.
    fn before_uninstall(&self, _receipt: &InstalledReceipt) -> Result<()> {
        Ok(())
    }

    /// Hook invoked to clean up a specific component during uninstall.
    fn uninstall_component(
        &self,
        _component_id: &str,
        _receipt: &InstalledReceipt,
    ) -> Result<()> {
        Ok(())
    }

    /// Hook invoked after uninstall cleanup finishes.
    fn after_uninstall(&self, _receipt: &InstalledReceipt) -> Result<()> {
        Ok(())
    }

    /// Best-effort rollback hook invoked if an installation fails mid-way.
    fn rollback(&self, _options: &InstallOptions) -> Result<()> {
        Ok(())
    }
}

/// Declarative external plugin manifest discovered from `plugins/*.plugin.json`.
///
/// Allows air-gapped or enterprise deployments to attach extra components,
/// pre-flight checks, or lifecycle hook executables without recompiling Rust.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalPluginManifest {
    pub id: String,
    pub display_name: String,
    #[serde(default = "default_manifest_version")]
    pub api_version: u32,
    #[serde(default = "default_plugin_priority")]
    pub priority: i32,
    #[serde(default)]
    pub platforms: Vec<String>,
    #[serde(default)]
    pub components: Vec<ExternalComponentDef>,
    #[serde(default)]
    pub env_checks: Vec<ExternalEnvCheckSpec>,
    #[serde(default)]
    pub hooks: ExternalHooksDef,
}

fn default_plugin_priority() -> i32 {
    100
}

fn default_manifest_version() -> u32 {
    1
}

/// Component declaration inside an external `*.plugin.json` manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalComponentDef {
    pub id: String,
    pub name_zh: String,
    pub name_en: String,
    pub desc_zh: String,
    pub desc_en: String,
    pub size_mb: f64,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub default_selected: bool,
    /// Relative path (to the manifest directory or payload root) of a `.zip` archive.
    pub payload_zip: Option<String>,
    /// Subdirectory under `install_dir` where `payload_zip` should be extracted (default: `extensions/<id>`).
    pub target_subdir: Option<String>,
    #[serde(default)]
    pub platforms: Vec<String>,
    #[serde(default)]
    pub env_vars: BTreeMap<String, String>,
}

/// External executable environment check declared in `*.plugin.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalEnvCheckSpec {
    pub key: String,
    pub label_zh: String,
    pub label_en: String,
    /// Executable path relative to manifest directory. Must print JSON `ExternalEnvCheckOutput` to stdout.
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub required: bool,
}

/// JSON output expected from an external environment check command.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalEnvCheckOutput {
    pub status: EnvCheckStatus,
    pub detail_zh: String,
    pub detail_en: String,
    pub badge_zh: String,
    pub badge_en: String,
}

/// Lifecycle hook executables declared in `*.plugin.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExternalHooksDef {
    pub before_install: Option<ExternalHookSpec>,
    pub after_install: Option<ExternalHookSpec>,
    pub before_uninstall: Option<ExternalHookSpec>,
    pub after_uninstall: Option<ExternalHookSpec>,
    pub rollback: Option<ExternalHookSpec>,
}

/// Command specification for an external lifecycle hook.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalHookSpec {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_hook_timeout_secs")]
    pub timeout_secs: u64,
}

fn default_hook_timeout_secs() -> u64 {
    30
}

/// Environment profile (`installer-profile.json`) separating external vs air-gapped behavior.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct InstallerProfile {
    pub profile_id: String,
    pub display_name_zh: String,
    pub display_name_en: String,
    pub branding: BrandingOverride,
    pub env_checks: EnvCheckProfileConfig,
    pub plugins: PluginProfileConfig,
    #[serde(default)]
    pub env_vars: BTreeMap<String, String>,
}

/// Optional branding field overrides supplied by a profile.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BrandingOverride {
    pub app_name: Option<String>,
    pub product_id: Option<String>,
    pub version: Option<String>,
    pub build_label_zh: Option<String>,
    pub build_label_en: Option<String>,
    pub tagline_zh: Option<String>,
    pub tagline_en: Option<String>,
    pub publisher: Option<String>,
    pub license_title_zh: Option<String>,
    pub license_title_en: Option<String>,
    pub license_sections: Option<Vec<LicenseSection>>,
    pub default_user_install_subpath: Option<String>,
    pub default_all_users_install_subpath: Option<String>,
    pub default_data_subpath: Option<String>,
    pub core_component_name_zh: Option<String>,
    pub core_component_name_en: Option<String>,
    pub core_component_desc_zh: Option<String>,
    pub core_component_desc_en: Option<String>,
    pub runtime_badge_label: Option<String>,
    pub ecosystem_badge_zh: Option<String>,
    pub ecosystem_badge_en: Option<String>,
    pub env_check_subtitle_zh: Option<String>,
    pub env_check_subtitle_en: Option<String>,
    pub install_dir_env_var: Option<String>,
}

/// Profile rules controlling built-in and custom environment checks.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvCheckProfileConfig {
    pub disabled_keys: Vec<String>,
    pub overrides: HashMap<String, EnvCheckOverride>,
    pub custom_checks: Vec<DeclarativeEnvCheck>,
}

/// Per-key overrides for built-in environment checks (`disk`, `memory`, `os`, etc.).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvCheckOverride {
    pub required: Option<bool>,
    pub min_mb: Option<u64>,
    pub min_gb: Option<u64>,
    pub label_zh: Option<String>,
    pub label_en: Option<String>,
}

/// Zero-code declarative environment check defined in `installer-profile.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeclarativeEnvCheck {
    pub key: String,
    pub label_zh: String,
    pub label_en: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub platforms: Vec<String>,
    #[serde(flatten)]
    pub kind: DeclarativeCheckKind,
}

/// Built-in evaluator kinds for declarative environment checks.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DeclarativeCheckKind {
    /// Checks whether a file or directory exists (supports `%VAR%`, `${INSTALL_DIR}`, `${PAYLOAD_DIR}`).
    File {
        path: String,
        #[serde(default)]
        must_be_dir: bool,
        pass_detail_zh: Option<String>,
        pass_detail_en: Option<String>,
        fail_detail_zh: Option<String>,
        fail_detail_en: Option<String>,
    },
    /// Checks whether an environment variable is set (and optionally equals `expected`).
    EnvVar {
        name: String,
        expected: Option<String>,
        pass_detail_zh: Option<String>,
        pass_detail_en: Option<String>,
        fail_detail_zh: Option<String>,
        fail_detail_en: Option<String>,
    },
    /// Checks whether a Windows registry key/value exists (and optionally equals `expected`).
    Registry {
        hive: String,
        subkey: String,
        value_name: Option<String>,
        expected: Option<String>,
        pass_detail_zh: Option<String>,
        pass_detail_en: Option<String>,
        fail_detail_zh: Option<String>,
        fail_detail_en: Option<String>,
    },
    /// Probes a TCP endpoint with bounded timeout (useful for air-gapped intranet gateways).
    Tcp {
        host: String,
        port: u16,
        #[serde(default = "default_tcp_timeout_ms")]
        timeout_ms: u64,
        pass_detail_zh: Option<String>,
        pass_detail_en: Option<String>,
        fail_detail_zh: Option<String>,
        fail_detail_en: Option<String>,
    },
    /// Executes an external command relative to payload directory expecting `ExternalEnvCheckOutput` JSON.
    Command {
        command: String,
        #[serde(default)]
        args: Vec<String>,
    },
}

fn default_tcp_timeout_ms() -> u64 {
    1500
}

/// Profile rules controlling built-in extension fallback and plugin/component filtering.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginProfileConfig {
    /// When `true`, also registers legacy built-in `OptionalComponentsPlugin` if no external plugins define them.
    pub include_legacy_builtin_extensions: bool,
    /// When `true`, offers the WinRestrictedSandbox component and its service.
    pub include_sandbox: bool,
    pub disabled_plugin_ids: Vec<String>,
    pub disabled_component_ids: Vec<String>,
}

impl Default for PluginProfileConfig {
    fn default() -> Self {
        Self {
            include_legacy_builtin_extensions: false,
            include_sandbox: true,
            disabled_plugin_ids: Vec::new(),
            disabled_component_ids: Vec::new(),
        }
    }
}

/// Returns current local wall-clock time formatted as `HH:MM:SS`.
pub fn current_hhmmss() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

/// Returns `true` when `platforms` is empty or matches `target_os` (`"windows"`, `"linux"`, `"macos"`, `"unix"`).
pub fn matches_platform(platforms: &[String], target_os: &str) -> bool {
    if platforms.is_empty() {
        return true;
    }
    let normalized_os = target_os.trim().to_ascii_lowercase();
    platforms.iter().any(|entry| {
        let p = entry.trim().to_ascii_lowercase();
        match p.as_str() {
            "all" | "*" => true,
            "win" | "win32" | "windows" => normalized_os == "windows",
            "linux" => normalized_os == "linux",
            "mac" | "macos" | "darwin" => normalized_os == "macos",
            "unix" | "posix" => matches!(normalized_os.as_str(), "linux" | "macos" | "freebsd"),
            other => other == normalized_os,
        }
    })
}

/// Returns `true` when `platforms` applies to the current compilation target OS.
pub fn matches_current_platform(platforms: &[String]) -> bool {
    matches_platform(platforms, std::env::consts::OS)
}

/// Expands `${INSTALL_DIR}`, `${BIN_DIR}`, and `${DATA_DIR}` placeholders inside declarative profile/plugin values.
pub fn expand_template_vars(raw: &str, install_dir: &Path, data_dir: &Path) -> String {
    raw.replace("${INSTALL_DIR}", &install_dir.to_string_lossy())
        .replace("${BIN_DIR}", &install_dir.join("bin").to_string_lossy())
        .replace("${DATA_DIR}", &data_dir.to_string_lossy())
}
