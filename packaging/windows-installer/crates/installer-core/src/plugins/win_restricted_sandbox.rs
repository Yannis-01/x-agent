//! The WinRestrictedSandbox (`wrsb.exe`) of a CodeAgent installation.
//!
//! The program goes next to the kernel, where the sandbox execution plugin
//! looks for it. Its Elevated mode needs a machine-wide service, which only an
//! administrator can register and only from a folder standard users cannot
//! change.

use crate::payload::extract_zip_safe;
use installer_plugin_api::{
    ComponentSpec, InstallOptions, InstallScope, InstalledReceipt, InstallerError, InstallerPlugin,
    LogLevel, PluginContext, Result,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

pub const SANDBOX_COMPONENT_ID: &str = "sandbox";

/// Where the program file sits relative to the installation folder: the
/// kernel is `bin/codeagent.exe` and the sandbox execution plugin looks in
/// `sandbox` next to it.
const PROGRAM_RELATIVE_PATH: &str = "bin/sandbox/wrsb.exe";

/// Runs `wrsb.exe` with the arguments of one service command.
pub type ServiceCommand = dyn Fn(&Path, &[&str]) -> Result<()> + Send + Sync;

/// Built-in plugin that installs the sandbox program and its service.
#[derive(Clone)]
pub struct WinRestrictedSandboxPlugin {
    pub size_mb_override: Option<f64>,
    run_service: Arc<ServiceCommand>,
    /// Whether the installer carries the sandbox program.
    payload_present: bool,
}

impl Default for WinRestrictedSandboxPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl WinRestrictedSandboxPlugin {
    pub fn new() -> Self {
        Self::with_size(None)
    }

    /// A plugin whose component shows the size it has in `payload-manifest.json`.
    pub fn with_size(size_mb_override: Option<f64>) -> Self {
        Self {
            size_mb_override,
            run_service: Arc::new(run_wrsb),
            payload_present: true,
        }
    }

    /// A plugin whose service commands go to `run_service` instead of a real
    /// `wrsb.exe`; for tests.
    pub fn with_service_command(run_service: Arc<ServiceCommand>) -> Self {
        Self {
            size_mb_override: None,
            run_service,
            payload_present: true,
        }
    }

    /// A plugin that offers the component only when the installer carries
    /// `components/sandbox.zip`.
    pub fn with_payload_present(mut self, payload_present: bool) -> Self {
        self.payload_present = payload_present;
        self
    }

    /// The sandbox program of the installation in `install_dir`.
    pub fn program_path(install_dir: &Path) -> PathBuf {
        install_dir.join(PROGRAM_RELATIVE_PATH)
    }
}

/// What the plugin does about the service for one install.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServicePlan {
    /// The service can be registered from this installation.
    Register,
    /// The installation cannot offer the service; the reason says why.
    Skip(&'static str),
}

/// Whether `options` lets the sandbox service be registered.
///
/// The service is machine-wide, so it needs an administrator token, and it
/// accepts only a program that standard users cannot replace. Only the
/// all-users scope guarantees both: the engine has already required the
/// token and the default folder is under Program Files.
pub fn plan_service(options: &InstallOptions) -> ServicePlan {
    if options.scope != InstallScope::AllUsers {
        ServicePlan::Skip(
            "the sandbox service needs an all-users installation; commands will use the unelevated mode only",
        )
    } else {
        ServicePlan::Register
    }
}

impl InstallerPlugin for WinRestrictedSandboxPlugin {
    fn id(&self) -> &str {
        "codeagent.sandbox"
    }

    fn display_name(&self) -> &str {
        "CodeAgent Sandboxed Execution"
    }

    fn priority(&self) -> i32 {
        1
    }

    fn components(&self) -> Vec<ComponentSpec> {
        if !self.payload_present {
            return Vec::new();
        }
        vec![ComponentSpec {
            id: SANDBOX_COMPONENT_ID.to_string(),
            name_zh: "隔离执行".to_string(),
            name_en: "Sandboxed Execution".to_string(),
            desc_zh: "用 WinRestrictedSandbox 运行 Agent 生成的 Shell 命令，Bash 命令只能在这种沙箱里运行".to_string(),
            desc_en: "Runs agent shell commands in WinRestrictedSandbox; Bash commands can only run in it".to_string(),
            size_mb: self.size_mb_override.unwrap_or(24.0),
            required: false,
            default_selected: true,
            payload_path: Some("components/sandbox.zip".to_string()),
            source_plugin_id: self.id().to_string(),
            env_vars: Default::default(),
        }]
    }

    fn install_component(
        &self,
        component_id: &str,
        ctx: &PluginContext<'_>,
    ) -> Result<Vec<String>> {
        if component_id != SANDBOX_COMPONENT_ID {
            return Ok(Vec::new());
        }
        let zip_path = ctx.payload_dir.join("components/sandbox.zip");
        let target = ctx
            .options
            .install_dir
            .join(PROGRAM_RELATIVE_PATH)
            .parent()
            .ok_or_else(|| InstallerError::InvalidPath(PROGRAM_RELATIVE_PATH.to_string()))?
            .to_path_buf();
        fs::create_dir_all(&target)?;
        let installed = extract_zip_safe(&zip_path, &target)?;
        if !Self::program_path(&ctx.options.install_dir).is_file() {
            return Err(InstallerError::PayloadVerification(
                "the sandbox payload has no wrsb.exe; build the installer with -WrsbBin <path to wrsb.exe>".to_string(),
            ));
        }
        let subdirectory = format!("bin/sandbox/");
        Ok(installed
            .iter()
            .map(|file| format!("{subdirectory}{file}"))
            .collect())
    }

    /// A running service keeps `wrsb.exe` open, so it has to stop before the
    /// program file is replaced.
    fn before_install(&self, ctx: &PluginContext<'_>) -> Result<()> {
        if !matches!(plan_service(ctx.options), ServicePlan::Register) {
            return Ok(());
        }
        let program = Self::program_path(&ctx.options.install_dir);
        if program.is_file() {
            let _ = (self.run_service)(&program, &["service", "stop"]);
        }
        Ok(())
    }

    fn after_install(&self, ctx: &PluginContext<'_>, receipt: &InstalledReceipt) -> Result<()> {
        if !receipt
            .components
            .iter()
            .any(|id| id == SANDBOX_COMPONENT_ID)
        {
            return Ok(());
        }
        let plan = plan_service(ctx.options);
        match plan {
            ServicePlan::Register => {
                let program = Self::program_path(&ctx.options.install_dir);
                match (self.run_service)(&program, &["service", "install"]) {
                    Ok(()) => ctx.log_info(
                        92,
                        "正在登记沙箱服务...",
                        "Registering the sandbox service...",
                        "已登记 WinRestrictedSandbox 服务，提权模式可用",
                        "Registered the WinRestrictedSandbox service; the elevated mode is available",
                    ),
                    Err(error) => warn(
                        ctx,
                        format!("沙箱服务登记失败，提权模式不可用：{error}"),
                        format!("The sandbox service was not registered; the elevated mode is unavailable: {error}"),
                    ),
                }
            }
            ServicePlan::Skip(reason) => warn(
                ctx,
                "未登记沙箱服务：仅在“为所有用户安装”模式下支持登记沙箱服务，命令将使用非提权模式运行".to_string(),
                format!("The sandbox service was not registered: {reason}"),
            ),
        }
        Ok(())
    }

    /// Removes the sandbox accounts and the service while the program that
    /// can still do it is in place.
    fn before_uninstall(&self, receipt: &InstalledReceipt) -> Result<()> {
        if !receipt
            .components
            .iter()
            .any(|id| id == SANDBOX_COMPONENT_ID)
        {
            return Ok(());
        }
        let program = Self::program_path(&receipt.install_dir);
        if !program.is_file() {
            return Ok(());
        }
        let state = sandbox_state_directory().filter(|state| state.is_dir());
        if let Some(state) = state {
            let state = state.to_string_lossy().into_owned();
            if let Err(error) = (self.run_service)(&program, &["--state-dir", &state, "cleanup"]) {
                tracing::warn!(error = %error, "sandbox cleanup during uninstall failed");
            }
        }
        if let Err(error) = (self.run_service)(&program, &["service", "uninstall"]) {
            tracing::warn!(error = %error, "sandbox service removal during uninstall failed");
        }
        Ok(())
    }

    fn uninstall_component(&self, component_id: &str, receipt: &InstalledReceipt) -> Result<()> {
        if component_id != SANDBOX_COMPONENT_ID {
            return Ok(());
        }
        let dir = Self::program_path(&receipt.install_dir)
            .parent()
            .map(Path::to_path_buf);
        if let Some(dir) = dir.filter(|dir| dir.is_dir()) {
            let _ = fs::remove_dir_all(dir);
        }
        Ok(())
    }

    fn rollback(&self, options: &InstallOptions) -> Result<()> {
        if !matches!(plan_service(options), ServicePlan::Register) {
            return Ok(());
        }
        let program = Self::program_path(&options.install_dir);
        if program.is_file() {
            let _ = (self.run_service)(&program, &["service", "install"]);
        }
        Ok(())
    }
}

/// `%LOCALAPPDATA%\CodeAgent\sandbox-state`, where the sandbox keeps its own
/// records; the same folder the sandbox execution plugin uses.
fn sandbox_state_directory() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|root| root.join("CodeAgent").join("sandbox-state"))
}

fn warn(ctx: &PluginContext<'_>, log_zh: String, log_en: String) {
    ctx.progress
        .emit(installer_plugin_api::InstallProgressEvent {
            percent: 92,
            stage_zh: "正在登记沙箱服务...".to_string(),
            stage_en: "Registering the sandbox service...".to_string(),
            time: installer_plugin_api::current_hhmmss(),
            log_zh,
            log_en,
            level: LogLevel::Warn,
        });
}

/// Runs one `wrsb.exe` service command and fails when it reports an error.
fn run_wrsb(program: &Path, args: &[&str]) -> Result<()> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    crate::integration::hide_console_window(&mut cmd);
    let output = cmd.output().map_err(|error| {
        InstallerError::IntegrationFailed(format!("starting the sandbox program failed: {error}"))
    })?;
    if output.status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(InstallerError::IntegrationFailed(if detail.is_empty() {
        format!("the sandbox program exited with {}", output.status)
    } else {
        format!("the sandbox program failed: {detail}")
    }))
}
