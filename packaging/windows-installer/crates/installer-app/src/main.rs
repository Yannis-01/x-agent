//! CodeAgent Installer entrypoint: supports Tauri v2 WebView2 GUI, silent install, and self-deleting uninstall.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;

use clap::{Parser, ValueEnum};
use commands::AppState;
use installer_core::integration::{is_elevated, relaunch_elevated};
use installer_core::payload::schedule_delete_on_reboot;
use installer_core::InstallerEngine;
use installer_plugin_api::{
    InstallOptions, InstallProgressEvent, InstallScope, LogLevel, ProgressSink,
};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{exit, Command};
use std::sync::{Arc, Mutex};
use tauri::Manager;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliScope {
    User,
    All,
}

#[derive(Debug, Parser)]
#[command(name = "codeagent-installer-ui", version, about = "CodeAgent Desktop Installer")]
struct Cli {
    /// Directory containing core.zip, components/*.zip, payload-manifest.json, and plugins/*.plugin.json
    #[arg(long)]
    payload_dir: Option<PathBuf>,

    /// Run installation or uninstallation headlessly without launching the WebView window
    #[arg(long)]
    silent: bool,

    /// Uninstall an existing CodeAgent installation
    #[arg(long)]
    uninstall: bool,

    /// Internal worker mode spawned from %TEMP% so uninstall can delete install_dir
    #[arg(long, hide = true)]
    uninstall_worker: bool,

    /// Also remove local data and cache directory during uninstall
    #[arg(long, hide = true)]
    remove_data: bool,

    /// Automatically start uninstall after UAC relaunch
    #[arg(long, hide = true)]
    auto_confirm_uninstall: bool,

    /// Mark installation as an in-place upgrade
    #[arg(long)]
    upgrade: bool,

    /// Override installation directory
    #[arg(long)]
    install_dir: Option<PathBuf>,

    /// Override local data & cache directory
    #[arg(long)]
    data_dir: Option<PathBuf>,

    /// Installation scope (`user` or `all`); defaults to previous install scope on upgrade or `user`
    #[arg(long, value_enum)]
    scope: Option<CliScope>,

    /// Comma-separated optional component IDs (defaults to `browser,semantic`)
    #[arg(long)]
    components: Option<String>,

    /// Do not modify PATH environment variable
    #[arg(long)]
    no_path: bool,

    /// Do not create a desktop shortcut
    #[arg(long)]
    no_shortcut: bool,

    /// Register background daemon auto-start on login
    #[arg(long)]
    auto_start: bool,

    /// Do not register Add/Remove Programs entry or copy uninstall.exe (useful for isolated tests)
    #[arg(long)]
    no_register_uninstaller: bool,

    /// Optional log output file for headless installs
    #[arg(long)]
    log_file: Option<PathBuf>,

    /// Internal JSON options file written before UAC relaunch
    #[arg(long, hide = true)]
    elevated_options_file: Option<PathBuf>,
}

struct HeadlessProgressSink {
    log_file: Option<Mutex<fs::File>>,
}

impl HeadlessProgressSink {
    fn new(path: Option<&Path>) -> Self {
        let log_file = path.and_then(|p| {
            if let Some(parent) = p.parent() {
                let _ = fs::create_dir_all(parent);
            }
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(p)
                .ok()
                .map(Mutex::new)
        });
        Self { log_file }
    }
}

impl ProgressSink for HeadlessProgressSink {
    fn emit(&self, event: InstallProgressEvent) {
        let line = format!("[{}%] [{}] {}", event.percent, event.time, event.log_en);
        if event.level == LogLevel::Error {
            eprintln!("{line}");
        } else {
            println!("{line}");
        }
        if let Some(file_mutex) = &self.log_file {
            if let Ok(mut fh) = file_mutex.lock() {
                let _ = writeln!(fh, "{line}");
            }
        }
    }
}

fn resolve_payload_dir(cli_dir: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = cli_dir {
        return dir;
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let sibling = parent.join("payload");
            if sibling.is_dir() {
                return sibling;
            }
        }
    }
    PathBuf::from("payload")
}

fn is_uninstaller_exe_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.eq_ignore_ascii_case("uninstall.exe"))
        .unwrap_or(false)
}

fn is_invoked_as_uninstaller() -> bool {
    std::env::current_exe()
        .ok()
        .as_deref()
        .map(is_uninstaller_exe_name)
        .unwrap_or(false)
}

fn resolve_uninstall_dir(
    cli_dir: Option<&Path>,
    invoked_as_uninstaller: bool,
    engine: &InstallerEngine,
) -> PathBuf {
    if let Some(dir) = cli_dir {
        return dir.to_path_buf();
    }
    if invoked_as_uninstaller {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(parent) = exe.parent() {
                return parent.to_path_buf();
            }
        }
    }
    if let Some(env_dir) = std::env::var_os("CLI_INSTALL_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(env_dir);
    }
    if let Some(prev) = engine.detect_previous_install() {
        return prev.install_dir;
    }
    engine.default_paths(InstallScope::CurrentUser).0
}

fn schedule_temp_uninstaller_cleanup_if_needed() {
    if let Ok(exe) = std::env::current_exe() {
        let is_temp_copy = exe
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.to_ascii_lowercase().starts_with("codeagent-uninstaller-"))
            .unwrap_or(false);
        if is_temp_copy {
            let temp_root = fs::canonicalize(std::env::temp_dir())
                .unwrap_or_else(|_| std::env::temp_dir());
            let exe_canon = fs::canonicalize(&exe).unwrap_or_else(|_| exe.clone());
            if exe_canon.starts_with(&temp_root) {
                schedule_delete_on_reboot(&exe);
            }
        }
    }
}

/// If the running executable lives inside `install_dir`, copies it to `%TEMP%` and spawns it
/// with `args` so the parent process can exit and release all file locks on `install_dir`.
/// Returns `Ok(true)` if relaunched from `%TEMP%`, or `Ok(false)` if already running outside `install_dir`.
fn relaunch_from_temp_if_inside(
    install_dir: &Path,
    prefix: &str,
    args: &[String],
) -> Result<bool, String> {
    let current_exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let canonical_exe = fs::canonicalize(&current_exe).unwrap_or(current_exe.clone());
    let canonical_inst = fs::canonicalize(install_dir).unwrap_or_else(|_| install_dir.to_path_buf());

    if canonical_exe.starts_with(&canonical_inst) {
        let worker_exe = std::env::temp_dir().join(format!(
            "{prefix}-{}.exe",
            std::process::id()
        ));
        fs::copy(&current_exe, &worker_exe).map_err(|e| e.to_string())?;
        Command::new(&worker_exe)
            .args(args)
            .spawn()
            .map_err(|e| e.to_string())?;
        return Ok(true);
    }
    Ok(false)
}

fn filter_nsis_args<I>(args: I) -> Vec<std::ffi::OsString>
where
    I: IntoIterator<Item = std::ffi::OsString>,
{
    // Strip NSIS-specific switches (/S, /D=...) forwarded by GetParameters so clap parses cleanly.
    // Per NSIS CLI semantics, /D= is always the final parameter and consumes the rest of the command line
    // (including unquoted spaces); NSIS has already resolved $INSTDIR and passed --install-dir "$INSTDIR".
    let mut filtered = Vec::new();
    for (idx, arg) in args.into_iter().enumerate() {
        if idx == 0 {
            filtered.push(arg);
            continue;
        }
        let s = arg.to_string_lossy();
        if s.eq_ignore_ascii_case("/S") {
            continue;
        }
        if s.to_ascii_uppercase().starts_with("/D=") {
            break;
        }
        filtered.push(arg);
    }
    filtered
}

fn parse_cli_args() -> Cli {
    Cli::parse_from(filter_nsis_args(std::env::args_os()))
}

fn build_silent_install_options(cli: &Cli, engine: &InstallerEngine) -> InstallOptions {
    let cli_scope = cli.scope.map(|s| match s {
        CliScope::User => InstallScope::CurrentUser,
        CliScope::All => InstallScope::AllUsers,
    });
    let initial_scope = cli_scope.unwrap_or(InstallScope::CurrentUser);
    let (def_inst, _) = engine.default_paths(initial_scope);
    let install_dir = cli
        .install_dir
        .clone()
        .or_else(|| {
            std::env::var_os("CLI_INSTALL_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or(def_inst);

    // When silently upgrading an existing installation (e.g., via `Setup.exe /S /D=<root>`),
    // preserve the existing receipt's scope, data_dir, components, and integration toggles
    // unless explicitly overridden on the CLI.
    let existing = engine.read_installed_receipt(&install_dir);
    let scope = cli_scope
        .or_else(|| existing.as_ref().map(|r| r.scope))
        .unwrap_or(InstallScope::CurrentUser);
    let (_, def_data) = engine.default_paths(scope);
    let data_dir = cli
        .data_dir
        .clone()
        .or_else(|| {
            existing
                .as_ref()
                .map(|r| r.data_dir.clone())
                .filter(|p| !installer_core::paths::is_legacy_resident_default_dir(p))
        })
        .unwrap_or(def_data);

    let selected_components = match &cli.components {
        Some(list) => list
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        None => match &existing {
            Some(prev) => prev
                .components
                .iter()
                .filter(|id| id.as_str() != "core")
                .cloned()
                .collect(),
            None => engine
                .list_components()
                .into_iter()
                .filter(|c| !c.required && c.default_selected)
                .map(|c| c.id)
                .collect(),
        },
    };

    let desktop_shortcut = if cli.no_shortcut {
        false
    } else {
        existing
            .as_ref()
            .map(|r| r.created_shortcut_path.is_some())
            .unwrap_or(true)
    };
    let add_to_path = if cli.no_path {
        false
    } else {
        existing
            .as_ref()
            .map(|r| r.added_to_path_dir.is_some())
            .unwrap_or(true)
    };
    let auto_start = if cli.auto_start {
        true
    } else {
        existing
            .as_ref()
            .map(|r| r.auto_start_name.is_some())
            .unwrap_or(false)
    };

    InstallOptions {
        install_dir,
        data_dir,
        scope,
        selected_components,
        desktop_shortcut,
        add_to_path,
        auto_start,
        upgrade: cli.upgrade || existing.is_some(),
        silent: true,
        register_uninstaller: !cli.no_register_uninstaller,
    }
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter("info")
        .with_target(false)
        .init();

    let cli = parse_cli_args();
    let payload_dir = resolve_payload_dir(cli.payload_dir.clone());
    let sink = HeadlessProgressSink::new(cli.log_file.as_deref());
    let engine = Arc::new(match InstallerEngine::with_defaults(payload_dir.clone()) {
        Ok(eng) => eng,
        Err(err) => {
            let msg = format!("Failed to initialize installer engine: {err}");
            eprintln!("{msg}");
            if let Some(file_mutex) = &sink.log_file {
                if let Ok(mut fh) = file_mutex.lock() {
                    let _ = writeln!(fh, "{msg}");
                }
            }
            exit(1);
        }
    });

    // Mode 1: Headless uninstall worker (runs from %TEMP%)
    if cli.uninstall_worker {
        schedule_temp_uninstaller_cleanup_if_needed();
        std::thread::sleep(std::time::Duration::from_millis(450));
        let Some(install_dir) = cli.install_dir else {
            eprintln!("--install-dir is required for --uninstall-worker");
            exit(2);
        };
        if let Err(err) =
            engine.execute_uninstall_with_progress(&install_dir, cli.remove_data, &sink)
        {
            eprintln!("Uninstall failed: {err}");
            exit(1);
        }
        return;
    }

    let invoked_as_uninstaller = is_invoked_as_uninstaller();
    let uninstall_mode = cli.uninstall || invoked_as_uninstaller;

    // Mode 2: Headless silent uninstall (--uninstall --silent, or uninstall.exe --silent)
    if uninstall_mode && cli.silent {
        let install_dir =
            resolve_uninstall_dir(cli.install_dir.as_deref(), invoked_as_uninstaller, &engine);

        // Elevate if uninstalling a system-wide installation without admin privileges.
        if let Some(receipt) = engine.read_installed_receipt(&install_dir) {
            if receipt.scope == InstallScope::AllUsers && !is_elevated() {
                let mut args = vec![
                    "--uninstall".to_string(),
                    "--install-dir".to_string(),
                    install_dir.to_string_lossy().to_string(),
                    "--silent".to_string(),
                ];
                if cli.remove_data {
                    args.push("--remove-data".to_string());
                }
                if relaunch_elevated(&args).is_ok() {
                    return;
                }
                exit(1);
            }
        }

        let mut worker_args = vec![
            "--uninstall-worker".to_string(),
            "--install-dir".to_string(),
            install_dir.to_string_lossy().to_string(),
            "--silent".to_string(),
        ];
        if cli.remove_data {
            worker_args.push("--remove-data".to_string());
        }
        if let Some(log_path) = &cli.log_file {
            worker_args.push("--log-file".to_string());
            worker_args.push(log_path.to_string_lossy().to_string());
        }

        match relaunch_from_temp_if_inside(&install_dir, "codeagent-uninstaller", &worker_args) {
            Ok(true) => return,
            Ok(false) => {
                if let Err(err) =
                    engine.execute_uninstall_with_progress(&install_dir, cli.remove_data, &sink)
                {
                    eprintln!("Uninstall failed: {err}");
                    exit(1);
                }
                return;
            }
            Err(err) => {
                eprintln!("Failed to start uninstall worker: {err}");
                exit(1);
            }
        }
    }

    // Mode 3: Interactive Uninstall GUI (double-clicking uninstall.exe or Control Panel Uninstall)
    if uninstall_mode {
        let install_dir =
            resolve_uninstall_dir(cli.install_dir.as_deref(), invoked_as_uninstaller, &engine);

        let mut gui_args = vec![
            "--uninstall".to_string(),
            "--install-dir".to_string(),
            install_dir.to_string_lossy().to_string(),
        ];
        if cli.auto_confirm_uninstall {
            gui_args.push("--auto-confirm-uninstall".to_string());
        }
        if cli.remove_data {
            gui_args.push("--remove-data".to_string());
        }

        // Copy ourselves to %TEMP% before opening the Uninstall UI so <install_dir>\uninstall.exe is unlocked.
        match relaunch_from_temp_if_inside(&install_dir, "codeagent-uninstaller-ui", &gui_args) {
            Ok(true) => return,
            Ok(false) => {
                schedule_temp_uninstaller_cleanup_if_needed();
            }
            Err(err) => {
                eprintln!("Failed to launch uninstaller UI from temp: {err}");
                exit(1);
            }
        }

        let app_name = engine.branding.app_name.clone();
        let state = AppState {
            engine,
            initial_install_dir: Some(install_dir.clone()),
            initial_data_dir: None,
            auto_resume_options: None,
            uninstall_target: Some(install_dir),
            auto_confirm_uninstall: cli.auto_confirm_uninstall,
            auto_remove_data: cli.remove_data,
        };

        tauri::Builder::default()
            .plugin(tauri_plugin_dialog::init())
            .manage(state)
            .setup(move |app| {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.set_title(&format!("{app_name} 卸载程序"));
                }
                Ok(())
            })
            .invoke_handler(tauri::generate_handler![
                commands::get_bootstrap_info,
                commands::run_env_checks,
                commands::inspect_disk_space,
                commands::start_install,
                commands::start_uninstall,
                commands::request_elevation,
                commands::request_uninstall_elevation,
                commands::launch_installed_app,
                commands::pick_folder,
                commands::minimize_window,
                commands::close_window,
            ])
            .run(tauri::generate_context!())
            .expect("error while running CodeAgent Uninstaller UI");
        return;
    }

    // Mode 4: Silent headless install
    if cli.silent {
        let options = build_silent_install_options(&cli, &engine);

        if let Err(err) = engine.execute_install(&options, &sink) {
            let msg = format!("Silent installation failed: {err}");
            eprintln!("{msg}");
            if let Some(file_mutex) = &sink.log_file {
                if let Ok(mut fh) = file_mutex.lock() {
                    let _ = writeln!(fh, "{msg}");
                }
            }
            exit(1);
        }
        return;
    }

    // Mode 5: Tauri v2 WebView2 Installer GUI
    let auto_resume_options = cli.elevated_options_file.as_ref().and_then(|path| {
        let raw = fs::read(path).ok()?;
        let _ = fs::remove_file(path);
        serde_json::from_slice::<InstallOptions>(&raw).ok()
    });

    let initial_install_dir = cli.install_dir.or_else(|| {
        std::env::var_os("CLI_INSTALL_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    });

    let state = AppState {
        engine,
        initial_install_dir,
        initial_data_dir: cli.data_dir,
        auto_resume_options,
        uninstall_target: None,
        auto_confirm_uninstall: false,
        auto_remove_data: false,
    };

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            commands::get_bootstrap_info,
            commands::run_env_checks,
            commands::inspect_disk_space,
            commands::start_install,
            commands::start_uninstall,
            commands::request_elevation,
            commands::request_uninstall_elevation,
            commands::launch_installed_app,
            commands::pick_folder,
            commands::minimize_window,
            commands::close_window,
        ])
        .run(tauri::generate_context!())
        .expect("error while running CodeAgent Installer UI");
}

#[cfg(test)]
mod tests {
    use super::{build_silent_install_options, filter_nsis_args, is_uninstaller_exe_name, Cli};
    use clap::Parser;
    use installer_core::InstallerEngine;
    use installer_plugin_api::{InstallScope, InstalledReceipt};
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    #[test]
    fn detects_uninstall_exe_case_insensitively() {
        assert!(is_uninstaller_exe_name(Path::new(
            r"D:\CodeAgentCLI\uninstall.exe"
        )));
        assert!(is_uninstaller_exe_name(Path::new(
            r"C:\Program Files\CodeAgent\UNINSTALL.EXE"
        )));
        assert!(!is_uninstaller_exe_name(Path::new(
            r"D:\dist\codeagent-installer-ui.exe"
        )));
        assert!(!is_uninstaller_exe_name(Path::new(
            r"D:\dist\CodeAgent-Setup-2.4.0-x64.exe"
        )));
    }

    #[test]
    fn filters_nsis_silent_and_spaced_destination_args() {
        let raw: Vec<OsString> = [
            "codeagent-installer-ui.exe",
            "--payload-dir",
            r"C:\Temp\payload",
            "--silent",
            "--install-dir",
            r"C:\Program Files\CodeAgent",
            "--no-path",
            "/S",
            r"/D=C:\Program",
            r"Files\CodeAgent",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();

        let cli = Cli::parse_from(filter_nsis_args(raw));
        assert!(cli.silent);
        assert!(cli.no_path);
        assert_eq!(
            cli.install_dir,
            Some(PathBuf::from(r"C:\Program Files\CodeAgent"))
        );
    }

    #[test]
    fn silent_upgrade_inherits_existing_receipt_configuration() {
        let dir = std::env::temp_dir().join(format!(
            "codeagent-silent-upgrade-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let data_dir = dir.join("custom-resident");
        let receipt = InstalledReceipt {
            product_id: "CodeAgent".to_string(),
            version: "2.3.0".to_string(),
            installed_at: "2026-12-10T00:00:00Z".to_string(),
            scope: InstallScope::AllUsers,
            install_dir: dir.clone(),
            data_dir: data_dir.clone(),
            components: vec!["core".to_string(), "sandbox".to_string()],
            created_shortcut_path: None,
            created_start_menu_shortcut: None,
            added_to_path_dir: Some(dir.join("bin")),
            configured_env_vars: vec![],
            auto_start_name: Some("CodeAgent".to_string()),
            uninstall_registry_key: None,
            installed_files: vec![],
        };
        std::fs::write(
            dir.join("install-receipt.json"),
            serde_json::to_vec_pretty(&receipt).unwrap(),
        )
        .unwrap();

        let engine = InstallerEngine::with_defaults(dir.join("payload")).unwrap();
        let cli = Cli::parse_from([
            "codeagent-installer-ui.exe",
            "--silent",
            "--install-dir",
            dir.to_str().unwrap(),
        ]);
        let opts = build_silent_install_options(&cli, &engine);
        let _ = std::fs::remove_dir_all(&dir);

        assert!(opts.upgrade);
        assert_eq!(opts.scope, InstallScope::AllUsers);
        assert_eq!(opts.data_dir, data_dir);
        assert_eq!(opts.selected_components, vec!["sandbox".to_string()]);
        assert!(!opts.desktop_shortcut);
        assert!(opts.add_to_path);
        assert!(opts.auto_start);
    }
}
