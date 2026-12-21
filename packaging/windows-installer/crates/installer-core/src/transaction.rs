//! Transactional installation, rollback, and clean uninstallation engine.

use crate::env_check::run_env_check_pipeline;
use crate::integration::{
    add_to_path, create_desktop_shortcut, create_start_menu_shortcut, find_env_install_locations,
    find_registered_install_locations, hide_console_window, is_elevated, register_uninstaller,
    remove_auto_start, remove_desktop_shortcut, remove_env_var_if_matches, remove_from_path,
    set_env_var, stop_processes_in_dir, unregister_uninstaller,
};
#[cfg(unix)]
use crate::integration::{
    apply_unix_shell_integration, cleanup_unix_shell_integration, create_bin_symlink,
    create_unix_desktop_entry, remove_bin_symlink, remove_unix_desktop_entry,
};
use crate::paths::{
    default_paths, inspect_disk_space, is_default_config_dir, is_legacy_resident_default_dir,
    validate_config_dir, MIN_REQUIRED_BYTES,
};
use crate::payload::{verify_manifest_entries, PayloadManifest};
use crate::plugin_manager::PluginManager;
use crate::plugins::{
    core_runtime::CORE_COMPONENT_ID, manifest_size_overrides_mb, register_core_plugin,
    register_default_plugins_with_manifest,
};
use crate::profile::{apply_branding_override, load_profile_optional};
use chrono::Local;
use installer_plugin_api::{
    expand_template_vars, ComponentSpec, DiskSpaceInfo, EnvCheckItem, InstallOptions,
    InstallProgressEvent, InstallScope, InstalledReceipt, InstallerError, InstallerProfile,
    LogLevel, PluginContext, PreviousInstallInfo, ProductBranding, ProgressSink, Result,
};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;
use tracing::{info, warn};

/// High-level facade coordinating environment detection, plugins, and install/uninstall transactions.
pub struct InstallerEngine {
    pub branding: ProductBranding,
    pub payload_dir: PathBuf,
    pub plugin_manager: PluginManager,
    pub profile: Option<InstallerProfile>,
    pub required_disk_bytes: u64,
    expected_manifest: Option<PayloadManifest>,
}

impl InstallerEngine {
    /// Creates an engine with profile overrides, built-in plugins,
    /// and any runtime `*.plugin.json` manifests discovered under `<payload_dir>/plugins`.
    pub fn with_defaults(payload_dir: PathBuf) -> Result<Self> {
        let manifest = PayloadManifest::load_optional(&payload_dir)?;
        let profile = load_profile_optional(&payload_dir)?;

        let mut plugin_manager = PluginManager::new();
        let include_legacy = profile
            .as_ref()
            .map(|p| p.plugins.include_legacy_builtin_extensions)
            .unwrap_or(false);
        let include_sandbox = profile
            .as_ref()
            .map(|p| p.plugins.include_sandbox)
            .unwrap_or(true);
        if include_legacy {
            register_default_plugins_with_manifest(&mut plugin_manager, manifest.as_ref(), include_sandbox);
        } else {
            register_core_plugin(&mut plugin_manager, manifest.as_ref(), include_sandbox);
        }

        if let Some(prof) = &profile {
            plugin_manager.apply_profile_config(&prof.plugins);
        }

        let mut search_dirs = vec![payload_dir.join("plugins")];
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                search_dirs.push(dir.join("plugins"));
            }
        }
        plugin_manager.discover_external_plugins(&search_dirs)?;
        plugin_manager.set_component_size_overrides(manifest_size_overrides_mb(manifest.as_ref()));

        let mut branding = ProductBranding::default();
        let mut required_disk_bytes = MIN_REQUIRED_BYTES;

        if let Some(m) = &manifest {
            if !m.version.trim().is_empty() {
                branding.version = m.version.clone();
                if cfg!(windows) {
                    branding.build_label_zh = format!("v{} · Windows 64 位原生构建", m.version);
                    branding.build_label_en = format!("v{} · Windows 64-bit native build", m.version);
                } else {
                    let arch = std::env::consts::ARCH;
                    branding.build_label_zh = format!("v{} · Linux ({arch}) 原生构建", m.version);
                    branding.build_label_en = format!("v{} · Linux ({arch}) native build", m.version);
                }
            }
            if let Some(core_entry) = m.entries.iter().find(|e| e.id == CORE_COMPONENT_ID) {
                let bytes = if core_entry.unpacked_bytes > 0 {
                    core_entry.unpacked_bytes
                } else {
                    core_entry.size_bytes
                };
                branding.core_size_mb =
                    (((bytes as f64) / (1024.0 * 1024.0) * 10.0).round() / 10.0).max(0.1);
            }
            let total_unpacked: u64 = m
                .entries
                .iter()
                .map(|e| if e.unpacked_bytes > 0 { e.unpacked_bytes } else { e.size_bytes })
                .sum();
            // Require total payload + 256 MB headroom (with 512 MB floor).
            required_disk_bytes = (total_unpacked + 256 * 1024 * 1024).max(MIN_REQUIRED_BYTES);
        }

        if let Some(prof) = &profile {
            apply_branding_override(&mut branding, &prof.branding);
        }

        Ok(Self {
            branding,
            payload_dir,
            plugin_manager,
            profile,
            required_disk_bytes,
            expected_manifest: manifest,
        })
    }

    /// Creates an engine with custom branding and a caller-supplied plugin manager.
    pub fn new(
        branding: ProductBranding,
        payload_dir: PathBuf,
        plugin_manager: PluginManager,
    ) -> Self {
        Self {
            branding,
            payload_dir,
            plugin_manager,
            profile: None,
            required_disk_bytes: MIN_REQUIRED_BYTES,
            expected_manifest: None,
        }
    }

    pub fn default_paths(&self, scope: InstallScope) -> (PathBuf, PathBuf) {
        default_paths(scope, &self.branding)
    }

    pub fn is_elevated(&self) -> bool {
        is_elevated()
    }

    pub fn inspect_disk_space(&self, path: &Path) -> DiskSpaceInfo {
        inspect_disk_space(path, is_elevated())
    }

    pub fn list_components(&self) -> Vec<ComponentSpec> {
        self.plugin_manager.all_components()
    }

    /// Detects an existing CodeAgent installation via Uninstall registry entries, env vars, and default directories.
    pub fn detect_previous_install(&self) -> Option<PreviousInstallInfo> {
        let mut candidates = find_registered_install_locations(&self.branding.product_id);
        candidates.extend(find_env_install_locations(
            &self.branding.install_dir_env_var,
        ));
        candidates.push((
            self.default_paths(InstallScope::CurrentUser).0,
            InstallScope::CurrentUser,
        ));
        candidates.push((
            self.default_paths(InstallScope::AllUsers).0,
            InstallScope::AllUsers,
        ));
        if cfg!(windows) {
            if let Some(local_app) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
                candidates.push((
                    PathBuf::from(local_app).join(r"Programs\CodeAgent"),
                    InstallScope::CurrentUser,
                ));
            }
            if let Some(program_files) = std::env::var_os("ProgramFiles").filter(|v| !v.is_empty()) {
                candidates.push((
                    PathBuf::from(program_files).join("CodeAgent"),
                    InstallScope::AllUsers,
                ));
            }
        } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            candidates.push((
                PathBuf::from(home).join(&self.branding.default_user_install_subpath),
                InstallScope::CurrentUser,
            ));
        }
        self.detect_previous_install_in_dirs(&candidates)
    }

    /// Detects an existing installation in the given ordered list of candidate directories.
    pub fn detect_previous_install_in_dirs(
        &self,
        candidates: &[(PathBuf, InstallScope)],
    ) -> Option<PreviousInstallInfo> {
        for (dir, fallback_scope) in candidates {
            if !dir.is_dir() {
                continue;
            }
            let receipt_path = dir.join("install-receipt.json");
            if receipt_path.is_file() {
                if let Ok(raw) = fs::read(&receipt_path) {
                    let clean = raw.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&raw);
                    if let Ok(receipt) = serde_json::from_slice::<InstalledReceipt>(clean) {
                        let data_dir = if is_legacy_resident_default_dir(&receipt.data_dir) {
                            self.default_paths(receipt.scope).1
                        } else {
                            receipt.data_dir
                        };
                        return Some(PreviousInstallInfo {
                            version: receipt.version,
                            scope: receipt.scope,
                            install_dir: receipt.install_dir,
                            data_dir,
                            components: receipt.components,
                            desktop_shortcut: receipt.created_shortcut_path.is_some(),
                            add_to_path: receipt.added_to_path_dir.is_some(),
                            auto_start: receipt.auto_start_name.is_some(),
                        });
                    }
                }
            }

            let paths_cfg = dir.join("config").join("installer-paths.json");
            let core_exe = dir.join(&self.branding.core_executable_rel_path);
            if paths_cfg.is_file() && core_exe.is_file() {
                if let Ok(raw) = fs::read(&paths_cfg) {
                    let clean = raw.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&raw);
                    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(clean) {
                        let scope = val
                            .get("scope")
                            .cloned()
                            .and_then(|v| serde_json::from_value::<InstallScope>(v).ok())
                            .unwrap_or(*fallback_scope);
                        let install_dir = val
                            .get("install_dir")
                            .and_then(|v| v.as_str())
                            .map(PathBuf::from)
                            .unwrap_or_else(|| dir.clone());
                        let data_dir = val
                            .get("data_dir")
                            .and_then(|v| v.as_str())
                            .map(PathBuf::from)
                            .filter(|p| !is_legacy_resident_default_dir(p))
                            .unwrap_or_else(|| self.default_paths(scope).1);
                        let version = val
                            .get("version")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.trim().is_empty())
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| self.branding.version.clone());
                        return Some(PreviousInstallInfo {
                            version,
                            scope,
                            install_dir,
                            data_dir,
                            components: vec![CORE_COMPONENT_ID.to_string()],
                            desktop_shortcut: true,
                            add_to_path: true,
                            auto_start: false,
                        });
                    }
                }
            }
        }
        None
    }

    pub fn run_env_checks(&self, install_dir: &Path) -> Vec<EnvCheckItem> {
        let plugin_checks = self.plugin_manager.plugin_env_checks(install_dir);
        run_env_check_pipeline(
            install_dir,
            is_elevated(),
            self.required_disk_bytes,
            self.profile.as_ref(),
            &self.payload_dir,
            plugin_checks,
        )
    }

    /// Executes the full transactional install workflow, rolling back on any failure.
    pub fn execute_install(
        &self,
        options: &InstallOptions,
        sink: &dyn ProgressSink,
    ) -> Result<InstalledReceipt> {
        let install_dir = &options.install_dir;

        let disk_info = self.inspect_disk_space(install_dir);
        if !disk_info.valid {
            return Err(InstallerError::InvalidPath(
                disk_info
                    .error_en
                    .unwrap_or_else(|| "invalid install directory".to_string()),
            ));
        }

        if let Err((_, err_en)) = validate_config_dir(&options.data_dir) {
            return Err(InstallerError::InvalidPath(err_en));
        }

        if (options.scope == InstallScope::AllUsers || disk_info.requires_elevation)
            && !is_elevated()
        {
            return Err(InstallerError::ElevationRequired);
        }

        let scope_zh = match options.scope {
            InstallScope::CurrentUser => "当前用户",
            InstallScope::AllUsers => "所有用户",
        };
        let scope_en = match options.scope {
            InstallScope::CurrentUser => "current user",
            InstallScope::AllUsers => "all users",
        };

        emit(
            sink,
            2,
            "正在初始化安装事务...",
            "Starting installation...",
            format!(
                "启动 {} v{} 安装程序（{scope_zh}）",
                self.branding.app_name, self.branding.version
            ),
            format!(
                "Started {} v{} setup ({scope_en})",
                self.branding.app_name, self.branding.version
            ),
            LogLevel::Info,
        );

        let mut tx = RollbackTracker::new(install_dir);

        match self.run_install_stages(options, sink, &mut tx) {
            Ok(receipt) => Ok(receipt),
            Err(err) => {
                emit(
                    sink,
                    0,
                    "安装失败，正在回滚更改...",
                    "Installation failed, rolling back changes...",
                    format!("安装出错：{err}，正在执行事务回滚"),
                    format!("Install error: {err}; rolling back transaction"),
                    LogLevel::Error,
                );
                tx.rollback();
                self.plugin_manager.run_rollback(options);
                Err(err)
            }
        }
    }

    /// Resolves all installer-managed environment variables for a planned installation.
    pub fn resolve_install_env_vars(
        &self,
        install_dir: &Path,
        data_dir: &Path,
        selected_components: &[String],
        include_install_dir_var: bool,
    ) -> std::collections::BTreeMap<String, String> {
        let components = self.list_components();
        let selected_set: std::collections::HashSet<&str> =
            selected_components.iter().map(|s| s.as_str()).collect();
        let optional_selected: Vec<ComponentSpec> = components
            .into_iter()
            .filter(|c| !c.required && selected_set.contains(c.id.as_str()))
            .collect();

        let mut env_map: std::collections::BTreeMap<String, String> =
            std::collections::BTreeMap::new();
        let install_env_var = self.branding.install_dir_env_var.trim();
        let uses_default_config_dir = is_default_config_dir(data_dir, &self.branding);
        if !install_env_var.is_empty() && include_install_dir_var {
            env_map.insert(
                install_env_var.to_string(),
                install_dir.to_string_lossy().to_string(),
            );
        }
        if !uses_default_config_dir {
            env_map.insert(
                "CODEAGENT3_CONFIG_DIR".to_string(),
                data_dir.to_string_lossy().to_string(),
            );
        }
        if let Some(prof) = &self.profile {
            for (k, v) in &prof.env_vars {
                let name = k.trim();
                if !name.is_empty() {
                    env_map.insert(
                        name.to_string(),
                        expand_template_vars(v, install_dir, data_dir),
                    );
                }
            }
        }
        for comp in &optional_selected {
            for (k, v) in &comp.env_vars {
                let name = k.trim();
                if !name.is_empty() {
                    env_map.insert(
                        name.to_string(),
                        expand_template_vars(v, install_dir, data_dir),
                    );
                }
            }
        }
        env_map
    }

    fn run_install_stages(
        &self,
        options: &InstallOptions,
        sink: &dyn ProgressSink,
        tx: &mut RollbackTracker,
    ) -> Result<InstalledReceipt> {
        let install_dir = &options.install_dir;
        let data_dir = &options.data_dir;
        let previous_receipt = self.read_installed_receipt(install_dir);

        // Stage 1: Verify payload manifest & SHA-256 digests (6% -> 12%)
        emit(
            sink,
            8,
            "正在校验安装包完整性...",
            "Verifying the installer...",
            format!("核验载荷目录 {}", self.payload_dir.display()),
            format!("Verifying payload under {}", self.payload_dir.display()),
            LogLevel::Info,
        );
        let live_manifest = PayloadManifest::load_optional(&self.payload_dir)?;
        if live_manifest.is_none() && self.expected_manifest.is_some() {
            return Err(InstallerError::PayloadVerification(format!(
                "missing payload manifest (`payload-manifest.json`) under {}",
                self.payload_dir.display()
            )));
        }
        if let Some(manifest) = live_manifest.as_ref().or(self.expected_manifest.as_ref()) {
            verify_manifest_entries(&self.payload_dir, manifest, &["core"])?;
            emit(
                sink,
                12,
                "正在校验安装包完整性...",
                "Verifying the installer...",
                format!(
                    "校验 {} v{} ({}) 载荷清单 ({} 项) SHA-256 通过",
                    self.branding.app_name,
                    self.branding.version,
                    std::env::consts::ARCH,
                    manifest.entries.len()
                ),
                format!(
                    "{} v{} ({}) manifest ({} entries) passed SHA-256 verification",
                    self.branding.app_name,
                    self.branding.version,
                    std::env::consts::ARCH,
                    manifest.entries.len()
                ),
                LogLevel::Info,
            );
        }

        let ctx = PluginContext {
            options,
            payload_dir: &self.payload_dir,
            branding: &self.branding,
            progress: sink,
        };

        // Stage 2: before_install hooks & create target directory (15% -> 22%)
        self.plugin_manager.run_before_install(&ctx)?;

        emit(
            sink,
            18,
            "正在创建目标安装目录...",
            "Creating the install folder...",
            format!("初始化目录 {}", install_dir.display()),
            format!("Initialized folder {}", install_dir.display()),
            LogLevel::Info,
        );
        if !install_dir.exists() {
            fs::create_dir_all(install_dir)?;
            tx.created_install_dir = true;
        }

        let stopped = stop_processes_in_dir(install_dir);
        if !stopped.is_empty() {
            let summary = stopped
                .iter()
                .map(|(name, pid)| format!("{name} (PID {pid})"))
                .collect::<Vec<_>>()
                .join(", ");
            emit(
                sink,
                22,
                "正在关闭目标目录中运行的服务...",
                "Stopping running services in target folder...",
                format!("检测到目标目录存在运行中的实例（{summary}），已自动关闭以完成覆盖安装"),
                format!("Stopped running instances in target folder ({summary}) before updating files"),
                LogLevel::Info,
            );
        }
        cleanup_stale_tmp_extracts(install_dir);

        // Stage 3: Deploy Core runtime (24% -> 46%)
        emit(
            sink,
            28,
            "正在部署核心内核与运行时...",
            "Installing core runtime and TUI...",
            format!(
                "部署核心组件：{} ({:.1} MB)",
                self.branding.core_component_name_zh, self.branding.core_size_mb
            ),
            format!(
                "Deploying core component: {} ({:.1} MB)",
                self.branding.core_component_name_en, self.branding.core_size_mb
            ),
            LogLevel::Info,
        );

        let mut installed_files = Vec::new();
        let core_files = self
            .plugin_manager
            .install_component(CORE_COMPONENT_ID, &ctx)?;
        for rel in &core_files {
            tx.track_file(install_dir.join(rel));
        }
        installed_files.extend(core_files);

        emit(
            sink,
            45,
            "正在部署核心内核与运行时...",
            "Installing core runtime and TUI...",
            format!(
                "解压 {} 与 {} 完成",
                self.branding.core_executable_rel_path, self.branding.tui_executable_rel_path
            ),
            format!(
                "Extracted {} and {}",
                self.branding.core_executable_rel_path, self.branding.tui_executable_rel_path
            ),
            LogLevel::Info,
        );

        // Stage 4: Deploy selected optional components (48% -> 70%)
        let all_comps = self.list_components();
        let selected_set: HashSet<&str> = options
            .selected_components
            .iter()
            .map(|s| s.as_str())
            .collect();
        let optional_selected: Vec<&ComponentSpec> = all_comps
            .iter()
            .filter(|c| {
                c.id != CORE_COMPONENT_ID && (c.required || selected_set.contains(c.id.as_str()))
            })
            .collect();

        if !optional_selected.is_empty() {
            let names_zh = optional_selected
                .iter()
                .map(|c| c.name_zh.as_str())
                .collect::<Vec<_>>()
                .join("、");
            let names_en = optional_selected
                .iter()
                .map(|c| c.name_en.as_str())
                .collect::<Vec<_>>()
                .join(", ");

            emit(
                sink,
                52,
                "正在安装已选扩展组件...",
                "Installing selected components...",
                format!("配置组件：{names_zh}"),
                format!("Configured components: {names_en}"),
                LogLevel::Info,
            );

            let total = optional_selected.len();
            for (idx, comp) in optional_selected.iter().enumerate() {
                let files = self.plugin_manager.install_component(&comp.id, &ctx)?;
                for rel in &files {
                    tx.track_file(install_dir.join(rel));
                }
                installed_files.extend(files);
                let pct = 52 + (((idx + 1) * 16) / total) as u8;
                emit(
                    sink,
                    pct,
                    "正在安装已选扩展组件...",
                    "Installing selected components...",
                    format!("已部署组件：{} (+{:.1} MB)", comp.name_zh, comp.size_mb),
                    format!("Installed component: {} (+{:.1} MB)", comp.name_en, comp.size_mb),
                    LogLevel::Info,
                );
            }
        } else {
            emit(
                sink,
                68,
                "正在安装已选扩展组件...",
                "Installing selected components...",
                "未选择额外可选组件，仅保留核心运行模块",
                "No optional components selected; keeping core runtime only",
                LogLevel::Info,
            );
        }

        // Stage 5: Initialize user configuration directory (70% -> 80%)
        emit(
            sink,
            72,
            "正在初始化配置目录...",
            "Preparing the configuration folder...",
            format!("绑定用户配置路径 {}", data_dir.display()),
            format!("Set user configuration path to {}", data_dir.display()),
            LogLevel::Info,
        );
        fs::create_dir_all(data_dir)?;
        let config_dir = install_dir.join("config");
        fs::create_dir_all(&config_dir)?;
        let path_cfg_rel = "config/installer-paths.json";
        let path_cfg = install_dir.join(path_cfg_rel);
        fs::write(
            &path_cfg,
            serde_json::to_vec_pretty(&serde_json::json!({
                "install_dir": install_dir,
                "data_dir": data_dir,
                "scope": options.scope,
                "version": self.branding.version,
            }))?,
        )?;
        tx.track_file(path_cfg);
        installed_files.push(path_cfg_rel.to_string());

        // Stage 6: OS-specific system integration (80% -> 92%)
        let bin_dir = install_dir.join("bin");
        let core_exe = install_dir.join(&self.branding.core_executable_rel_path);
        let icon_file = install_dir.join("codeagent.ico");
        let shortcut_icon = if icon_file.is_file() {
            icon_file.as_path()
        } else {
            core_exe.as_path()
        };

        // Persist install_dir env var (`CLI_INSTALL_DIR`) based on scope.
        // Only persist `CODEAGENT3_CONFIG_DIR` when the user chose a non-default config directory;
        // when keeping `~/.cac` (`%USERPROFILE%\.cac`), Core and TUI resolve it natively as the user home.
        let install_env_var = self.branding.install_dir_env_var.trim();
        #[cfg_attr(not(windows), allow(unused_variables))]
        let uses_default_config_dir = is_default_config_dir(data_dir, &self.branding);
        let env_map = self.resolve_install_env_vars(
            install_dir,
            data_dir,
            &options.selected_components,
            options.register_uninstaller || !cfg!(windows),
        );

        let mut added_path_dir = None;
        let configured_env_vars: Vec<(String, String)>;
        let mut created_shortcut_path = None;
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut created_start_menu_shortcut = None;
        let auto_start_name = None;
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut uninstall_reg_key = None;
        #[cfg_attr(windows, allow(unused_mut))]
        let mut created_symlinks = Vec::new();
        #[cfg_attr(windows, allow(unused_mut))]
        let mut modified_shell_files = Vec::new();

        #[cfg(windows)]
        {
            let mut win_env_vars = Vec::new();
            if options.add_to_path {
                add_to_path(&bin_dir, options.scope)?;
                added_path_dir = Some(bin_dir.clone());
                tx.added_path = Some((bin_dir.clone(), options.scope));
            }

            if options.register_uninstaller {
                for (name, val) in &env_map {
                    set_env_var(name, val, options.scope)?;
                    win_env_vars.push((name.clone(), val.clone()));
                    tx.env_vars.push((name.clone(), val.clone(), options.scope));
                }
                if uses_default_config_dir {
                    if let Some(prev) = &previous_receipt {
                        for (name, val) in &prev.configured_env_vars {
                            if name.eq_ignore_ascii_case("CODEAGENT3_CONFIG_DIR") {
                                let _ = remove_env_var_if_matches(name, val, prev.scope);
                            }
                        }
                    }
                }
            } else {
                let _ = (&set_env_var, &remove_env_var_if_matches);
            }
            configured_env_vars = win_env_vars;

            if options.desktop_shortcut && core_exe.is_file() {
                let lnk = create_desktop_shortcut(
                    &core_exe,
                    Path::new("%USERPROFILE%"),
                    &self.branding.app_name,
                    &self.branding.tagline_en,
                    shortcut_icon,
                    options.scope,
                )?;
                created_shortcut_path = Some(lnk.clone());
                tx.shortcuts.push(lnk);
            }

            if options.register_uninstaller && core_exe.is_file() {
                let sm_lnk = create_start_menu_shortcut(
                    &core_exe,
                    Path::new("%USERPROFILE%"),
                    &self.branding.app_name,
                    &self.branding.app_name,
                    &self.branding.tagline_en,
                    shortcut_icon,
                    options.scope,
                )?;
                created_start_menu_shortcut = Some(sm_lnk.clone());
                tx.shortcuts.push(sm_lnk);
            }

            if options.register_uninstaller {
                if let Ok(current_exe) = std::env::current_exe() {
                    let uninstaller_rel = "uninstall.exe";
                    let uninstaller_dest = install_dir.join(uninstaller_rel);
                    if current_exe != uninstaller_dest {
                        fs::copy(&current_exe, &uninstaller_dest)?;
                        tx.track_file(uninstaller_dest.clone());
                        installed_files.push(uninstaller_rel.to_string());
                    }
                    let est_kb = estimate_total_kb(&self.branding, &optional_selected);
                    let reg_key = register_uninstaller(
                        &self.branding,
                        install_dir,
                        &uninstaller_dest,
                        shortcut_icon,
                        est_kb,
                        options.scope,
                    )?;
                    uninstall_reg_key = Some(reg_key.clone());
                    tx.uninstall_key = Some((reg_key, options.scope));
                }
            }
        }

        #[cfg(unix)]
        {
            let _ = (&add_to_path, &set_env_var, create_desktop_shortcut, create_start_menu_shortcut, register_uninstaller, shortcut_icon);
            configured_env_vars = env_map.into_iter().collect();
            if options.add_to_path {
                added_path_dir = Some(bin_dir.clone());
            }

            let (shell_rel_files, shell_rc_files) = apply_unix_shell_integration(
                install_dir,
                options.add_to_path,
                &configured_env_vars,
                options.scope,
                options.register_uninstaller,
            )?;
            for rel in shell_rel_files {
                tx.track_file(install_dir.join(&rel));
                installed_files.push(rel);
            }
            for rc_path in shell_rc_files {
                tx.shell_files.push(rc_path.clone());
                modified_shell_files.push(rc_path);
            }

            if options.register_uninstaller && options.add_to_path && core_exe.is_file() {
                if let Some(link) = create_bin_symlink(&core_exe, options.scope)? {
                    tx.symlinks.push(link.clone());
                    created_symlinks.push(link);
                }
            }

            if options.desktop_shortcut && core_exe.is_file() {
                if let Some(desktop) = create_unix_desktop_entry(&core_exe, &self.branding, options.scope)? {
                    tx.shortcuts.push(desktop.clone());
                    created_shortcut_path = Some(desktop);
                }
            }

            if options.register_uninstaller {
                if let Ok(current_exe) = std::env::current_exe() {
                    use std::os::unix::fs::PermissionsExt;
                    let uninstaller_rel = "uninstall";
                    let uninstaller_dest = install_dir.join(uninstaller_rel);
                    if current_exe != uninstaller_dest {
                        fs::copy(&current_exe, &uninstaller_dest)?;
                        let _ = fs::set_permissions(&uninstaller_dest, fs::Permissions::from_mode(0o755));
                        tx.track_file(uninstaller_dest.clone());
                        installed_files.push(uninstaller_rel.to_string());
                    }
                }
            }
        }

        #[cfg(not(any(windows, unix)))]
        {
            let _ = (&bin_dir, &shortcut_icon, env_map);
        }

        let path_log_zh = if options.add_to_path {
            "已将 codeagent 加入系统 PATH"
        } else {
            "跳过 PATH 配置"
        };
        let path_log_en = if options.add_to_path {
            "Added codeagent to PATH"
        } else {
            "Skipped PATH configuration"
        };
        let shortcut_log_zh = if created_shortcut_path.is_some() {
            if cfg!(windows) {
                "已创建桌面与开始菜单快捷方式"
            } else {
                "已创建桌面应用菜单入口 (.desktop)"
            }
        } else if cfg!(windows) {
            "未创建桌面快捷方式"
        } else {
            "未创建桌面菜单入口"
        };
        let shortcut_log_en = if created_shortcut_path.is_some() {
            if cfg!(windows) {
                "Created desktop & Start Menu shortcuts"
            } else {
                "Created .desktop application entry"
            }
        } else if cfg!(windows) {
            "Skipped desktop shortcut"
        } else {
            "Skipped desktop entry"
        };

        let env_log_zh = if options.register_uninstaller && !install_env_var.is_empty() {
            match options.scope {
                InstallScope::CurrentUser => {
                    format!(" · 已写入用户环境变量 {install_env_var}")
                }
                InstallScope::AllUsers => {
                    format!(" · 已写入系统环境变量 {install_env_var}")
                }
            }
        } else {
            String::new()
        };
        let env_log_en = if options.register_uninstaller && !install_env_var.is_empty() {
            match options.scope {
                InstallScope::CurrentUser => format!(" · Set user env {install_env_var}"),
                InstallScope::AllUsers => format!(" · Set system env {install_env_var}"),
            }
        } else {
            String::new()
        };

        let integration_en = if cfg!(windows) {
            "Applying Windows integration settings..."
        } else {
            "Applying Linux integration settings..."
        };
        emit(
            sink,
            86,
            "正在写入系统集成配置...",
            integration_en,
            format!("{path_log_zh} · {shortcut_log_zh}{env_log_zh}"),
            format!("{path_log_en} · {shortcut_log_en}{env_log_en}"),
            LogLevel::Info,
        );

        let mut installed_comp_ids = vec![CORE_COMPONENT_ID.to_string()];
        installed_comp_ids.extend(optional_selected.iter().map(|c| c.id.clone()));

        if let Some(prev) = &previous_receipt {
            if let Some(old_auto) = &prev.auto_start_name {
                let _ = remove_auto_start(old_auto, prev.scope);
            }
            for old_comp in &prev.components {
                if old_comp != CORE_COMPONENT_ID
                    && !installed_comp_ids.iter().any(|id| id == old_comp)
                {
                    let _ = self.plugin_manager.run_uninstall_component(old_comp, prev);
                }
            }
        }

        let receipt = InstalledReceipt {
            product_id: self.branding.product_id.clone(),
            version: self.branding.version.clone(),
            installed_at: Local::now().to_rfc3339(),
            scope: options.scope,
            install_dir: install_dir.clone(),
            data_dir: data_dir.clone(),
            components: installed_comp_ids,
            created_shortcut_path,
            created_start_menu_shortcut,
            added_to_path_dir: added_path_dir,
            configured_env_vars,
            auto_start_name,
            uninstall_registry_key: uninstall_reg_key,
            installed_files,
            profile_id: self.profile.as_ref().map(|p| p.profile_id.clone()),
            created_symlinks,
            modified_shell_files,
        };

        let receipt_path = install_dir.join("install-receipt.json");
        fs::write(&receipt_path, serde_json::to_vec_pretty(&receipt)?)?;
        tx.track_file(receipt_path);

        // Stage 7: Post-install self-check & after_install plugin hooks (92% -> 100%)
        let (check_zh, check_en) = self_check_runtime(&core_exe);
        let verify_stage_zh = if cfg!(windows) {
            "正在验证本地运行时与签名..."
        } else {
            "正在验证程序可执行状态..."
        };
        emit(
            sink,
            94,
            verify_stage_zh,
            "Verifying the local runtime and executable...",
            check_zh,
            check_en,
            LogLevel::Info,
        );

        self.plugin_manager.run_after_install(&ctx, &receipt)?;

        let done_stage_zh = if cfg!(windows) {
            "安装已完成，即将进入结果页..."
        } else {
            "安装已完成"
        };
        let done_stage_en = if cfg!(windows) {
            "Installation complete. Opening results..."
        } else {
            "Installation complete"
        };
        emit(
            sink,
            100,
            done_stage_zh,
            done_stage_en,
            format!(
                "{} v{} 部署成功",
                self.branding.app_name, self.branding.version
            ),
            format!(
                "{} v{} installed successfully",
                self.branding.app_name, self.branding.version
            ),
            LogLevel::Info,
        );

        info!(install_dir = %install_dir.display(), "installation completed successfully");
        Ok(receipt)
    }

    /// Reads `<install_dir>/install-receipt.json` if present and valid.
    pub fn read_installed_receipt(&self, install_dir: &Path) -> Option<InstalledReceipt> {
        let receipt_path = install_dir.join("install-receipt.json");
        let raw = fs::read(&receipt_path).ok()?;
        let stripped = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&raw);
        serde_json::from_slice::<InstalledReceipt>(stripped).ok()
    }

    /// Uninstalls an existing installation using `<install_dir>/install-receipt.json`.
    pub fn execute_uninstall(&self, install_dir: &Path) -> Result<()> {
        self.execute_uninstall_with_progress(install_dir, false, &NoopProgressSink)
    }

    /// Uninstalls an existing installation and streams structured progress events.
    pub fn execute_uninstall_with_progress(
        &self,
        install_dir: &Path,
        remove_data_dir: bool,
        sink: &dyn ProgressSink,
    ) -> Result<()> {
        emit(
            sink,
            5,
            "正在读取安装清单...",
            "Reading installation receipt...",
            format!("读取卸载目标目录 {}", install_dir.display()),
            format!("Inspecting installation directory {}", install_dir.display()),
            LogLevel::Info,
        );

        let receipt_path = install_dir.join("install-receipt.json");
        if !receipt_path.is_file() {
            return Err(InstallerError::UninstallFailed(format!(
                "install receipt not found in {}",
                install_dir.display()
            )));
        }
        let raw = fs::read(&receipt_path)?;
        let stripped = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&raw);
        let receipt: InstalledReceipt = serde_json::from_slice(stripped)?;

        if receipt.scope == InstallScope::AllUsers && !is_elevated() {
            return Err(InstallerError::ElevationRequired);
        }

        let stopped = stop_processes_in_dir(install_dir).len();
        if stopped > 0 {
            emit(
                sink,
                15,
                "正在结束运行中的进程...",
                "Stopping running processes...",
                format!("已自动停止 {stopped} 个运行中的目标目录进程"),
                format!("Stopped {stopped} running process(es) in target directory"),
                LogLevel::Info,
            );
        } else {
            emit(
                sink,
                15,
                "正在检查运行中的进程...",
                "Checking running processes...",
                "目标目录无运行中的冲突进程",
                "No running processes found in target directory",
                LogLevel::Info,
            );
        }
        cleanup_stale_tmp_extracts(install_dir);

        emit(
            sink,
            28,
            "正在执行扩展卸载钩子...",
            "Running plugin uninstall hooks...",
            format!("卸载 {} 项已安装组件及插件钩子", receipt.components.len()),
            format!(
                "Uninstalling {} installed component(s) and running hooks",
                receipt.components.len()
            ),
            LogLevel::Info,
        );
        self.plugin_manager.run_before_uninstall(&receipt)?;

        for comp_id in &receipt.components {
            self.plugin_manager
                .run_uninstall_component(comp_id, &receipt)?;
        }

        emit(
            sink,
            52,
            "正在清理系统集成与环境变量...",
            if cfg!(windows) {
                "Removing Windows integration and environment variables..."
            } else {
                "Removing Linux integration and environment variables..."
            },
            if cfg!(windows) {
                "移除 PATH、环境变量、快捷方式与卸载注册表项"
            } else {
                "移除 PATH、Shell 集成、快捷方式与卸载辅助脚本"
            },
            if cfg!(windows) {
                "Removing PATH, environment variables, shortcuts, and uninstall registry key"
            } else {
                "Removing PATH, shell integration, shortcuts, and uninstall helper"
            },
            LogLevel::Info,
        );
        if let Some(path_dir) = &receipt.added_to_path_dir {
            let _ = remove_from_path(path_dir, receipt.scope);
        }
        for (name, val) in &receipt.configured_env_vars {
            let _ = remove_env_var_if_matches(name, val, receipt.scope);
        }
        if let Some(shortcut) = &receipt.created_shortcut_path {
            let _ = remove_desktop_shortcut(shortcut);
        }
        if let Some(sm_shortcut) = &receipt.created_start_menu_shortcut {
            let _ = remove_desktop_shortcut(sm_shortcut);
        }
        if let Some(auto_name) = &receipt.auto_start_name {
            let _ = remove_auto_start(auto_name, receipt.scope);
        }
        if let Some(reg_key) = &receipt.uninstall_registry_key {
            let _ = unregister_uninstaller(reg_key, receipt.scope);
        }
        #[cfg(unix)]
        {
            for sym in &receipt.created_symlinks {
                let _ = remove_bin_symlink(sym, install_dir);
            }
            cleanup_unix_shell_integration(&receipt.modified_shell_files);
            if let Some(shortcut) = &receipt.created_shortcut_path {
                let _ = remove_unix_desktop_entry(shortcut);
            }
        }

        emit(
            sink,
            76,
            "正在删除程序文件...",
            "Removing application files...",
            format!("清理安装目录 {}", install_dir.display()),
            format!("Deleting application files in {}", install_dir.display()),
            LogLevel::Info,
        );
        for rel in &receipt.installed_files {
            let target = install_dir.join(rel);
            if target.is_file() {
                remove_file_resilient(&target);
            }
        }
        let marker = install_dir.join("install.complete");
        if marker.is_file() {
            remove_file_resilient(&marker);
        }
        remove_file_resilient(&receipt_path);

        for subdir in ["bin", "config", "extensions"] {
            let p = install_dir.join(subdir);
            if p.is_dir() {
                let _ = fs::remove_dir_all(&p);
            }
        }
        remove_dir_resilient(install_dir);

        if remove_data_dir {
            let safe_data_dir = receipt.data_dir.is_dir()
                && receipt.data_dir != install_dir
                && receipt.data_dir.parent().is_some();
            if safe_data_dir {
                emit(
                    sink,
                    90,
                    "正在清理用户配置目录...",
                    "Removing user configuration folder...",
                    format!("删除用户配置目录 {}", receipt.data_dir.display()),
                    format!("Deleting user configuration directory {}", receipt.data_dir.display()),
                    LogLevel::Info,
                );
                let _ = fs::remove_dir_all(&receipt.data_dir);
            }
        } else {
            emit(
                sink,
                90,
                "保留用户配置目录...",
                "Preserving user configuration folder...",
                format!("已保留用户配置目录 {}", receipt.data_dir.display()),
                format!("Preserved user configuration directory {}", receipt.data_dir.display()),
                LogLevel::Info,
            );
        }

        self.plugin_manager.run_after_uninstall(&receipt)?;

        emit(
            sink,
            100,
            "卸载已完成",
            "Uninstallation complete",
            format!("{} v{} 已成功卸载", self.branding.app_name, receipt.version),
            format!(
                "{} v{} uninstalled successfully",
                self.branding.app_name, receipt.version
            ),
            LogLevel::Info,
        );
        info!(install_dir = %install_dir.display(), remove_data_dir, "uninstallation completed");
        Ok(())
    }

    /// Launches the installed `codeagent.exe` in a real interactive terminal window.
    pub fn launch_installed_app(&self, install_dir: &Path, data_dir: Option<&Path>) -> Result<()> {
        let core_exe = install_dir.join(&self.branding.core_executable_rel_path);
        if !core_exe.is_file() {
            return Err(InstallerError::InvalidPath(format!(
                "installed executable not found: {}",
                core_exe.display()
            )));
        }

        let resolved_data_dir = data_dir.map(PathBuf::from).or_else(|| {
            let receipt_path = install_dir.join("install-receipt.json");
            let raw = fs::read(receipt_path).ok()?;
            let receipt: InstalledReceipt = serde_json::from_slice(&raw).ok()?;
            Some(receipt.data_dir)
        });

        let work_dir = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .unwrap_or_else(|| install_dir.to_path_buf());

        let mut cmd = Command::new(&core_exe);
        cmd.current_dir(&work_dir);
        match &resolved_data_dir {
            Some(dd) if !is_default_config_dir(dd, &self.branding) => {
                cmd.env("CODEAGENT3_CONFIG_DIR", dd);
            }
            _ => {
                cmd.env_remove("CODEAGENT3_CONFIG_DIR");
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
            cmd.creation_flags(CREATE_NEW_CONSOLE);
        }
        cmd.spawn().map_err(|e| {
            InstallerError::IntegrationFailed(format!(
                "failed to launch {}: {e}",
                core_exe.display()
            ))
        })?;
        Ok(())
    }
}

struct NoopProgressSink;

impl ProgressSink for NoopProgressSink {
    fn emit(&self, _event: InstallProgressEvent) {}
}

fn remove_file_resilient(path: &Path) {
    for attempt in 0..6 {
        if !path.exists() {
            return;
        }
        if fs::remove_file(path).is_ok() {
            return;
        }
        if attempt < 5 {
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
    }
}

fn remove_dir_resilient(path: &Path) {
    for attempt in 0..6 {
        if !path.exists() {
            return;
        }
        if fs::remove_dir(path).is_ok() {
            return;
        }
        if attempt < 5 {
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
    }
}

fn cleanup_stale_tmp_extracts(install_dir: &Path) {
    for dir in [install_dir.join("bin"), install_dir.join("bin").join("tui")] {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file() {
                    if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                        if name.ends_with(".tmp_extract") || name.contains(".old.") {
                            let _ = fs::remove_file(&p);
                        }
                    }
                }
            }
        }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn estimate_total_kb(branding: &ProductBranding, optional: &[&ComponentSpec]) -> u32 {
    let total_mb = branding.core_size_mb + optional.iter().map(|c| c.size_mb).sum::<f64>();
    (total_mb * 1024.0).round().max(1024.0) as u32
}

fn self_check_runtime(core_exe: &Path) -> (String, String) {
    if !core_exe.is_file() {
        return (
            "核心可执行文件尚未找到（跳过自检）".to_string(),
            "Core executable not present (skipped self-check)".to_string(),
        );
    }
    let start = Instant::now();
    let mut cmd = Command::new(core_exe);
    cmd.arg("--version");
    hide_console_window(&mut cmd);
    match cmd.output() {
        Ok(out) if out.status.success() => {
            let ver = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let ms = start.elapsed().as_millis();
            (
                format!("本地二进制自检成功（{ver}），耗时 {ms} ms"),
                format!("Runtime check passed ({ver}) in {ms} ms"),
            )
        }
        Ok(out) => (
            format!("运行时自检返回状态码：{}", out.status),
            format!("Runtime check exited with {}", out.status),
        ),
        Err(err) => (
            format!("运行时自检异常：{err}"),
            format!("Runtime check error: {err}"),
        ),
    }
}

fn emit(
    sink: &dyn ProgressSink,
    percent: u8,
    stage_zh: impl Into<String>,
    stage_en: impl Into<String>,
    log_zh: impl Into<String>,
    log_en: impl Into<String>,
    level: LogLevel,
) {
    sink.emit(InstallProgressEvent {
        percent,
        stage_zh: stage_zh.into(),
        stage_en: stage_en.into(),
        time: Local::now().format("%H:%M:%S").to_string(),
        log_zh: log_zh.into(),
        log_en: log_en.into(),
        level,
    });
}

struct RollbackTracker {
    install_dir: PathBuf,
    created_install_dir: bool,
    created_files: Vec<PathBuf>,
    added_path: Option<(PathBuf, InstallScope)>,
    env_vars: Vec<(String, String, InstallScope)>,
    shortcuts: Vec<PathBuf>,
    #[cfg_attr(windows, allow(dead_code))]
    symlinks: Vec<PathBuf>,
    #[cfg_attr(windows, allow(dead_code))]
    shell_files: Vec<PathBuf>,
    uninstall_key: Option<(String, InstallScope)>,
}

impl RollbackTracker {
    fn new(install_dir: &Path) -> Self {
        Self {
            install_dir: install_dir.to_path_buf(),
            created_install_dir: false,
            created_files: Vec::new(),
            added_path: None,
            env_vars: Vec::new(),
            shortcuts: Vec::new(),
            symlinks: Vec::new(),
            shell_files: Vec::new(),
            uninstall_key: None,
        }
    }

    fn track_file(&mut self, path: PathBuf) {
        self.created_files.push(path);
    }

    fn rollback(&self) {
        if let Some((reg_key, scope)) = &self.uninstall_key {
            let _ = unregister_uninstaller(reg_key, *scope);
        }
        #[cfg(unix)]
        {
            for sym in &self.symlinks {
                let _ = remove_bin_symlink(sym, &self.install_dir);
            }
            cleanup_unix_shell_integration(&self.shell_files);
        }
        for lnk in &self.shortcuts {
            let _ = remove_desktop_shortcut(lnk);
        }
        for (name, val, scope) in &self.env_vars {
            let _ = remove_env_var_if_matches(name, val, *scope);
        }
        if let Some((dir, scope)) = &self.added_path {
            let _ = remove_from_path(dir, *scope);
        }
        for file in self.created_files.iter().rev() {
            if file.is_file() {
                if let Err(err) = fs::remove_file(file) {
                    warn!(file = %file.display(), error = %err, "failed to remove file during rollback");
                }
            }
        }
        if self.created_install_dir && self.install_dir.is_dir() {
            let _ = fs::remove_dir_all(&self.install_dir);
        }
    }
}
