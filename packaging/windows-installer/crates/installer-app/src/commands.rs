//! Tauri IPC command handlers bridging the WebView frontend to `installer-core`.

use installer_core::integration::{relaunch_elevated, spawn_elevated_process};
use installer_core::InstallerEngine;
use installer_plugin_api::{
    ComponentSpec, DiskSpaceInfo, EnvCheckItem, InstallOptions, InstallProgressEvent, InstallScope,
    InstalledReceipt, PreviousInstallInfo, ProductBranding, ProgressSink,
};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::ipc::Channel;
use tauri::{AppHandle, State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

/// Shared Tauri application state.
pub struct AppState {
    pub engine: Arc<InstallerEngine>,
    pub initial_install_dir: Option<PathBuf>,
    pub initial_data_dir: Option<PathBuf>,
    pub auto_resume_options: Option<InstallOptions>,
    pub uninstall_target: Option<PathBuf>,
    pub auto_confirm_uninstall: bool,
    pub auto_remove_data: bool,
}

/// Metadata supplied to the WebView UI when launched in uninstall mode.
#[derive(Debug, Clone, Serialize)]
pub struct UninstallInfo {
    pub install_dir: String,
    pub data_dir: String,
    pub version: String,
    pub scope: InstallScope,
    pub components: Vec<String>,
    pub requires_elevation: bool,
    pub receipt_found: bool,
    pub auto_confirm: bool,
    pub auto_remove_data: bool,
}

/// Initial metadata returned to the WebView UI on startup.
#[derive(Debug, Clone, Serialize)]
pub struct BootstrapInfo {
    pub mode: String,
    pub branding: ProductBranding,
    pub is_elevated: bool,
    pub default_user_install_dir: String,
    pub default_user_data_dir: String,
    pub default_all_users_install_dir: String,
    pub default_all_users_data_dir: String,
    pub components: Vec<ComponentSpec>,
    pub initial_install_dir: Option<String>,
    pub initial_data_dir: Option<String>,
    pub auto_resume_options: Option<InstallOptions>,
    pub previous_install: Option<PreviousInstallInfo>,
    pub uninstall_info: Option<UninstallInfo>,
}

struct TauriChannelSink {
    channel: Channel<InstallProgressEvent>,
}

impl ProgressSink for TauriChannelSink {
    fn emit(&self, event: InstallProgressEvent) {
        let _ = self.channel.send(event);
    }
}

#[tauri::command]
pub fn get_bootstrap_info(state: State<'_, AppState>) -> BootstrapInfo {
    let (user_inst, user_data) = state.engine.default_paths(InstallScope::CurrentUser);
    let (all_inst, all_data) = state.engine.default_paths(InstallScope::AllUsers);
    let elevated = state.engine.is_elevated();

    let (mode, uninstall_info, previous_install) = if let Some(target_dir) = &state.uninstall_target
    {
        let info = match state.engine.read_installed_receipt(target_dir) {
            Some(receipt) => UninstallInfo {
                install_dir: target_dir.to_string_lossy().to_string(),
                data_dir: receipt.data_dir.to_string_lossy().to_string(),
                version: receipt.version,
                scope: receipt.scope,
                components: receipt.components,
                requires_elevation: receipt.scope == InstallScope::AllUsers && !elevated,
                receipt_found: true,
                auto_confirm: state.auto_confirm_uninstall,
                auto_remove_data: state.auto_remove_data,
            },
            None => UninstallInfo {
                install_dir: target_dir.to_string_lossy().to_string(),
                data_dir: user_data.to_string_lossy().to_string(),
                version: state.engine.branding.version.clone(),
                scope: InstallScope::CurrentUser,
                components: Vec::new(),
                requires_elevation: false,
                receipt_found: false,
                auto_confirm: false,
                auto_remove_data: false,
            },
        };
        ("uninstall".to_string(), Some(info), None)
    } else {
        (
            "install".to_string(),
            None,
            state.engine.detect_previous_install(),
        )
    };

    BootstrapInfo {
        mode,
        branding: state.engine.branding.clone(),
        is_elevated: elevated,
        default_user_install_dir: user_inst.to_string_lossy().to_string(),
        default_user_data_dir: user_data.to_string_lossy().to_string(),
        default_all_users_install_dir: all_inst.to_string_lossy().to_string(),
        default_all_users_data_dir: all_data.to_string_lossy().to_string(),
        components: state.engine.list_components(),
        initial_install_dir: state
            .initial_install_dir
            .as_ref()
            .map(|p| p.to_string_lossy().to_string()),
        initial_data_dir: state
            .initial_data_dir
            .as_ref()
            .map(|p| p.to_string_lossy().to_string()),
        auto_resume_options: state.auto_resume_options.clone(),
        previous_install,
        uninstall_info,
    }
}

#[tauri::command]
pub async fn run_env_checks(
    state: State<'_, AppState>,
    install_dir: String,
) -> std::result::Result<Vec<EnvCheckItem>, String> {
    let engine = Arc::clone(&state.engine);
    let path = PathBuf::from(install_dir);
    tauri::async_runtime::spawn_blocking(move || engine.run_env_checks(&path))
        .await
        .map_err(|e| format!("env check task panicked: {e}"))
}

#[tauri::command]
pub async fn inspect_disk_space(
    state: State<'_, AppState>,
    path: String,
) -> std::result::Result<DiskSpaceInfo, String> {
    let engine = Arc::clone(&state.engine);
    let pb = PathBuf::from(path);
    tauri::async_runtime::spawn_blocking(move || engine.inspect_disk_space(&pb))
        .await
        .map_err(|e| format!("disk space check task panicked: {e}"))
}

#[tauri::command]
pub async fn start_install(
    state: State<'_, AppState>,
    options: InstallOptions,
    on_progress: Channel<InstallProgressEvent>,
) -> std::result::Result<InstalledReceipt, String> {
    let engine = Arc::clone(&state.engine);
    tauri::async_runtime::spawn_blocking(move || {
        let sink = TauriChannelSink {
            channel: on_progress,
        };
        engine
            .execute_install(&options, &sink)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("install worker task panicked: {e}"))?
}

#[tauri::command]
pub async fn start_uninstall(
    state: State<'_, AppState>,
    install_dir: String,
    remove_data_dir: bool,
    on_progress: Channel<InstallProgressEvent>,
) -> std::result::Result<(), String> {
    let engine = Arc::clone(&state.engine);
    let target = PathBuf::from(install_dir);
    tauri::async_runtime::spawn_blocking(move || {
        let sink = TauriChannelSink {
            channel: on_progress,
        };
        engine
            .execute_uninstall_with_progress(&target, remove_data_dir, &sink)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("uninstall worker task panicked: {e}"))?
}

#[tauri::command]
pub async fn request_uninstall_elevation(
    install_dir: String,
    remove_data_dir: bool,
) -> std::result::Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut args = vec![
            "--uninstall".to_string(),
            "--install-dir".to_string(),
            install_dir,
            "--auto-confirm-uninstall".to_string(),
        ];
        if remove_data_dir {
            args.push("--remove-data".to_string());
        }
        relaunch_elevated(&args).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("uninstall elevation task panicked: {e}"))?
}

#[tauri::command]
pub async fn request_elevation(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
    options: InstallOptions,
) -> std::result::Result<(), String> {
    let payload_dir = state.engine.payload_dir.clone();
    let resume_file = std::env::temp_dir().join(format!(
        "codeagent-elevate-{}.json",
        std::process::id()
    ));
    let payload = serde_json::to_vec_pretty(&options).map_err(|e| e.to_string())?;
    std::fs::write(&resume_file, payload).map_err(|e| e.to_string())?;

    let args = vec![
        "--payload-dir".to_string(),
        payload_dir.to_string_lossy().to_string(),
        "--elevated-options-file".to_string(),
        resume_file.to_string_lossy().to_string(),
    ];

    let resume_for_spawn = resume_file.clone();
    let child = tauri::async_runtime::spawn_blocking(move || {
        spawn_elevated_process(&args).map_err(|e| {
            let _ = std::fs::remove_file(&resume_for_spawn);
            e.to_string()
        })
    })
    .await
    .map_err(|e| {
        let _ = std::fs::remove_file(&resume_file);
        format!("elevation task panicked: {e}")
    })??;

    // Hide the non-elevated window immediately so only the elevated installer window is visible,
    // while keeping this parent process alive until the elevated child exits so NSIS `ExecWait`
    // does not delete `$PLUGINSDIR\payload` mid-installation.
    let _ = window.hide();

    let exit_code = tauri::async_runtime::spawn_blocking(move || {
        let code = child.wait();
        let _ = std::fs::remove_file(&resume_file);
        code
    })
    .await
    .unwrap_or(1);

    app.exit(exit_code);
    Ok(())
}

#[tauri::command]
pub async fn launch_installed_app(
    state: State<'_, AppState>,
    install_dir: String,
    data_dir: Option<String>,
) -> std::result::Result<(), String> {
    let engine = Arc::clone(&state.engine);
    let data_pb = data_dir
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    tauri::async_runtime::spawn_blocking(move || {
        engine
            .launch_installed_app(&PathBuf::from(install_dir), data_pb.as_deref())
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("launch task panicked: {e}"))?
}

#[tauri::command]
pub async fn pick_folder(
    app: AppHandle,
    window: WebviewWindow,
    initial_path: Option<String>,
) -> Option<String> {
    let mut dialog = app.dialog().file().set_parent(&window);
    if let Some(dir) = initial_path.filter(|p| !p.trim().is_empty()) {
        let candidate: PathBuf = PathBuf::from(&dir).components().collect();
        if candidate.is_dir() {
            dialog = dialog.set_directory(candidate);
        } else if let Some(parent) = candidate.parent().filter(|p| p.is_dir()) {
            dialog = dialog.set_directory(parent);
        }
    }
    let (tx, mut rx) = tauri::async_runtime::channel(1);
    dialog.pick_folder(move |fp| {
        let selected = fp
            .and_then(|p| p.into_path().ok())
            .map(|p| p.to_string_lossy().to_string());
        let _ = tx.try_send(selected);
    });
    rx.recv().await.flatten()
}

#[tauri::command]
pub fn minimize_window(window: WebviewWindow) -> std::result::Result<(), String> {
    window.minimize().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn close_window(window: WebviewWindow) -> std::result::Result<(), String> {
    window.close().map_err(|e| e.to_string())
}
