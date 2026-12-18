//! Dual-layer plugin manager: compile-time Rust plugins + runtime JSON manifests.

use crate::integration::hide_console_window;
use crate::payload::extract_zip_safe;
use installer_plugin_api::{
    matches_current_platform, ComponentSpec, EnvCheckItem, EnvCheckStatus, ExternalComponentDef,
    ExternalEnvCheckOutput, ExternalHookSpec, ExternalPluginManifest, InstallOptions,
    InstalledReceipt, InstallerError, InstallerPlugin, PluginContext, PluginProfileConfig, Result,
};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tracing::{info, warn};

/// Registry managing built-in Rust trait plugins and runtime external plugins.
pub struct PluginManager {
    plugins: Vec<Box<dyn InstallerPlugin>>,
    disabled_plugin_ids: HashSet<String>,
    disabled_component_ids: HashSet<String>,
    component_size_overrides_mb: HashMap<String, f64>,
}

impl Default for PluginManager {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginManager {
    pub fn new() -> Self {
        Self {
            plugins: Vec::new(),
            disabled_plugin_ids: HashSet::new(),
            disabled_component_ids: HashSet::new(),
            component_size_overrides_mb: HashMap::new(),
        }
    }

    /// Registers a compile-time Rust plugin and maintains priority ordering.
    pub fn register<P: InstallerPlugin + 'static>(&mut self, plugin: P) {
        self.plugins.push(Box::new(plugin));
        self.sort_plugins();
    }

    /// Configures disabled plugins/components from `installer-profile.json`.
    pub fn apply_profile_config(&mut self, cfg: &PluginProfileConfig) {
        self.disabled_plugin_ids = cfg.disabled_plugin_ids.iter().cloned().collect();
        self.disabled_component_ids = cfg.disabled_component_ids.iter().cloned().collect();
        self.plugins
            .retain(|p| !self.disabled_plugin_ids.contains(p.id()));
    }

    /// Supplies real unpacked component sizes (in MB) from `payload-manifest.json`.
    pub fn set_component_size_overrides(&mut self, overrides: HashMap<String, f64>) {
        self.component_size_overrides_mb = overrides;
    }

    fn sort_plugins(&mut self) {
        self.plugins
            .sort_by_key(|p| (p.priority(), p.id().to_string()));
    }

    /// Scans `search_dirs` for `*.plugin.json` manifests and loads them as runtime plugins.
    pub fn discover_external_plugins(&mut self, search_dirs: &[PathBuf]) -> Result<usize> {
        let mut loaded = 0usize;
        let mut seen_ids: HashSet<String> =
            self.plugins.iter().map(|p| p.id().to_string()).collect();

        for dir in search_dirs {
            if !dir.is_dir() {
                continue;
            }
            let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)?
                .filter_map(|e| e.ok().map(|item| item.path()))
                .filter(|p| {
                    p.is_file()
                        && p.file_name()
                            .and_then(|n| n.to_str())
                            .map(|n| n.ends_with(".plugin.json"))
                            .unwrap_or(false)
                })
                .collect();
            entries.sort();

            for manifest_path in entries {
                let raw = std::fs::read(&manifest_path)?;
                let clean = raw.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&raw);
                let manifest: ExternalPluginManifest = serde_json::from_slice(clean).map_err(|e| {
                    InstallerError::PluginFailed {
                        plugin_id: manifest_path.display().to_string(),
                        message: format!("invalid plugin manifest JSON: {e}"),
                    }
                })?;

                if self.disabled_plugin_ids.contains(&manifest.id) {
                    info!(plugin_id = %manifest.id, "skipping plugin disabled by profile");
                    continue;
                }
                if !matches_current_platform(&manifest.platforms) {
                    info!(plugin_id = %manifest.id, "skipping plugin not targeting current platform");
                    continue;
                }
                if seen_ids.contains(&manifest.id) {
                    warn!(plugin_id = %manifest.id, "skipping duplicate external plugin id");
                    continue;
                }
                seen_ids.insert(manifest.id.clone());
                let base_dir = manifest_path
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .to_path_buf();
                info!(plugin_id = %manifest.id, path = %manifest_path.display(), "loaded external installer plugin");
                self.plugins
                    .push(Box::new(ExternalManifestPlugin { manifest, base_dir }));
                loaded += 1;
            }
        }
        self.sort_plugins();
        Ok(loaded)
    }

    pub fn plugins(&self) -> &[Box<dyn InstallerPlugin>] {
        &self.plugins
    }

    /// Collects all enabled components offered by registered plugins (deduplicated by component id).
    pub fn all_components(&self) -> Vec<ComponentSpec> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for plugin in &self.plugins {
            for mut comp in plugin.components() {
                if !comp.required && self.disabled_component_ids.contains(&comp.id) {
                    continue;
                }
                if let Some(mb) = self.component_size_overrides_mb.get(&comp.id) {
                    comp.size_mb = *mb;
                }
                if seen.insert(comp.id.clone()) {
                    out.push(comp);
                }
            }
        }
        out
    }

    /// Collects additional environment checks from all plugins.
    pub fn plugin_env_checks(&self, install_dir: &Path) -> Vec<EnvCheckItem> {
        let mut out = Vec::new();
        for plugin in &self.plugins {
            out.extend(plugin.env_checks(install_dir));
        }
        out
    }

    /// Finds the plugin that owns `component_id` and delegates installation.
    pub fn install_component(
        &self,
        component_id: &str,
        ctx: &PluginContext<'_>,
    ) -> Result<Vec<String>> {
        for plugin in &self.plugins {
            if plugin.components().iter().any(|c| c.id == component_id) {
                return plugin.install_component(component_id, ctx);
            }
        }
        Err(InstallerError::PluginFailed {
            plugin_id: component_id.to_string(),
            message: format!("no plugin owns component `{component_id}`"),
        })
    }

    pub fn run_before_install(&self, ctx: &PluginContext<'_>) -> Result<()> {
        for plugin in &self.plugins {
            plugin.before_install(ctx)?;
        }
        Ok(())
    }

    pub fn run_after_install(
        &self,
        ctx: &PluginContext<'_>,
        receipt: &InstalledReceipt,
    ) -> Result<()> {
        for plugin in &self.plugins {
            plugin.after_install(ctx, receipt)?;
        }
        Ok(())
    }

    pub fn run_before_uninstall(&self, receipt: &InstalledReceipt) -> Result<()> {
        for plugin in &self.plugins {
            plugin.before_uninstall(receipt)?;
        }
        Ok(())
    }

    pub fn run_uninstall_component(
        &self,
        component_id: &str,
        receipt: &InstalledReceipt,
    ) -> Result<()> {
        for plugin in &self.plugins {
            if plugin.components().iter().any(|c| c.id == component_id) {
                plugin.uninstall_component(component_id, receipt)?;
            }
        }
        Ok(())
    }

    pub fn run_after_uninstall(&self, receipt: &InstalledReceipt) -> Result<()> {
        for plugin in &self.plugins {
            plugin.after_uninstall(receipt)?;
        }
        Ok(())
    }

    pub fn run_rollback(&self, options: &InstallOptions) {
        for plugin in self.plugins.iter().rev() {
            if let Err(err) = plugin.rollback(options) {
                warn!(plugin_id = %plugin.id(), error = %err, "rollback hook error");
            }
        }
    }
}

/// Adapter exposing a declarative `*.plugin.json` manifest as an [`InstallerPlugin`].
struct ExternalManifestPlugin {
    manifest: ExternalPluginManifest,
    base_dir: PathBuf,
}

#[derive(Serialize)]
struct HookPayload<'a, T: Serialize> {
    hook: &'a str,
    plugin_id: &'a str,
    data: &'a T,
}

impl ExternalManifestPlugin {
    fn resolve_path(&self, rel: &str, payload_dir: Option<&Path>) -> PathBuf {
        let candidate = self.base_dir.join(rel);
        if candidate.exists() {
            return candidate;
        }
        if let Some(root) = payload_dir {
            let from_root = root.join(rel);
            if from_root.exists() {
                return from_root;
            }
        }
        candidate
    }

    fn find_component(&self, id: &str) -> Option<&ExternalComponentDef> {
        self.manifest.components.iter().find(|c| c.id == id)
    }

    fn invoke_hook<T: Serialize>(
        &self,
        hook_name: &str,
        spec: &ExternalHookSpec,
        data: &T,
    ) -> Result<()> {
        let cmd_path = self.resolve_path(&spec.command, None);
        if !cmd_path.is_file() {
            return Err(InstallerError::PluginFailed {
                plugin_id: self.manifest.id.clone(),
                message: format!("hook executable not found: {}", cmd_path.display()),
            });
        }
        let body = serde_json::to_vec(&HookPayload {
            hook: hook_name,
            plugin_id: &self.manifest.id,
            data,
        })?;

        let mut cmd = Command::new(&cmd_path);
        cmd.args(&spec.args)
            .current_dir(&self.base_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        hide_console_window(&mut cmd);
        let mut child = cmd
            .spawn()
            .map_err(|e| InstallerError::PluginFailed {
                plugin_id: self.manifest.id.clone(),
                message: format!("failed to start hook `{hook_name}`: {e}"),
            })?;

        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(&body);
        }

        let deadline = Instant::now() + Duration::from_secs(spec.timeout_secs.max(1));
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        let out = child.wait_with_output().ok();
                        let stderr = out
                            .map(|o| String::from_utf8_lossy(&o.stderr).trim().to_string())
                            .unwrap_or_default();
                        return Err(InstallerError::PluginFailed {
                            plugin_id: self.manifest.id.clone(),
                            message: format!(
                                "hook `{hook_name}` exited with {status}: {stderr}"
                            ),
                        });
                    }
                    return Ok(());
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        return Err(InstallerError::PluginFailed {
                            plugin_id: self.manifest.id.clone(),
                            message: format!(
                                "hook `{hook_name}` timed out after {}s",
                                spec.timeout_secs
                            ),
                        });
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(e) => {
                    return Err(InstallerError::PluginFailed {
                        plugin_id: self.manifest.id.clone(),
                        message: format!("hook `{hook_name}` wait error: {e}"),
                    });
                }
            }
        }
    }
}

impl InstallerPlugin for ExternalManifestPlugin {
    fn id(&self) -> &str {
        &self.manifest.id
    }

    fn display_name(&self) -> &str {
        &self.manifest.display_name
    }

    fn priority(&self) -> i32 {
        self.manifest.priority
    }

    fn components(&self) -> Vec<ComponentSpec> {
        self.manifest
            .components
            .iter()
            .filter(|c| matches_current_platform(&c.platforms))
            .map(|c| ComponentSpec {
                id: c.id.clone(),
                name_zh: c.name_zh.clone(),
                name_en: c.name_en.clone(),
                desc_zh: c.desc_zh.clone(),
                desc_en: c.desc_en.clone(),
                size_mb: c.size_mb,
                required: c.required,
                default_selected: c.default_selected,
                payload_path: c.payload_zip.clone(),
                source_plugin_id: self.manifest.id.clone(),
                env_vars: c.env_vars.clone(),
            })
            .collect()
    }

    fn env_checks(&self, install_dir: &Path) -> Vec<EnvCheckItem> {
        let mut results = Vec::new();
        for check in &self.manifest.env_checks {
            let exe = self.resolve_path(&check.command, None);
            let mut cmd = Command::new(&exe);
            cmd.args(&check.args)
                .env("CODEAGENT_INSTALL_DIR", install_dir)
                .current_dir(&self.base_dir);
            hide_console_window(&mut cmd);
            let output = cmd.output();
            match output {
                Ok(out) if out.status.success() => {
                    match serde_json::from_slice::<ExternalEnvCheckOutput>(&out.stdout) {
                        Ok(parsed) => results.push(EnvCheckItem {
                            key: check.key.clone(),
                            label_zh: check.label_zh.clone(),
                            label_en: check.label_en.clone(),
                            detail_zh: parsed.detail_zh,
                            detail_en: parsed.detail_en,
                            badge_zh: parsed.badge_zh,
                            badge_en: parsed.badge_en,
                            status: parsed.status,
                            required: check.required,
                        }),
                        Err(e) => results.push(EnvCheckItem {
                            key: check.key.clone(),
                            label_zh: check.label_zh.clone(),
                            label_en: check.label_en.clone(),
                            detail_zh: format!("插件检测输出无效: {e}"),
                            detail_en: format!("Invalid plugin check output: {e}"),
                            badge_zh: "异常".to_string(),
                            badge_en: "Error".to_string(),
                            status: EnvCheckStatus::Fail,
                            required: check.required,
                        }),
                    }
                }
                Ok(out) => {
                    let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    results.push(EnvCheckItem {
                        key: check.key.clone(),
                        label_zh: check.label_zh.clone(),
                        label_en: check.label_en.clone(),
                        detail_zh: if msg.is_empty() {
                            "插件环境检查未通过".to_string()
                        } else {
                            msg.clone()
                        },
                        detail_en: if msg.is_empty() {
                            "Plugin environment check failed".to_string()
                        } else {
                            msg
                        },
                        badge_zh: "未通过".to_string(),
                        badge_en: "Failed".to_string(),
                        status: EnvCheckStatus::Fail,
                        required: check.required,
                    });
                }
                Err(e) => results.push(EnvCheckItem {
                    key: check.key.clone(),
                    label_zh: check.label_zh.clone(),
                    label_en: check.label_en.clone(),
                    detail_zh: format!("无法执行检测程序: {e}"),
                    detail_en: format!("Failed to launch check command: {e}"),
                    badge_zh: "失败".to_string(),
                    badge_en: "Failed".to_string(),
                    status: EnvCheckStatus::Fail,
                    required: check.required,
                }),
            }
        }
        results
    }

    fn before_install(&self, ctx: &PluginContext<'_>) -> Result<()> {
        if let Some(hook) = &self.manifest.hooks.before_install {
            self.invoke_hook("before_install", hook, ctx.options)?;
        }
        Ok(())
    }

    fn install_component(
        &self,
        component_id: &str,
        ctx: &PluginContext<'_>,
    ) -> Result<Vec<String>> {
        let def = self
            .find_component(component_id)
            .ok_or_else(|| InstallerError::PluginFailed {
                plugin_id: self.manifest.id.clone(),
                message: format!("unknown component `{component_id}`"),
            })?;

        let subdir = def
            .target_subdir
            .clone()
            .unwrap_or_else(|| format!("extensions/{component_id}"));
        let dest_dir = ctx.options.install_dir.join(&subdir);
        let mut files = Vec::new();

        if let Some(zip_rel) = &def.payload_zip {
            let zip_path = self.resolve_path(zip_rel, Some(ctx.payload_dir));
            if zip_path.is_file() {
                for rel in extract_zip_safe(&zip_path, &dest_dir)? {
                    files.push(format!("{subdir}/{rel}").replace('\\', "/"));
                }
            }
        }

        std::fs::create_dir_all(&dest_dir)?;
        let marker_rel = format!("{subdir}/extension.json").replace('\\', "/");
        let marker_path = ctx.options.install_dir.join(&marker_rel);
        std::fs::write(
            &marker_path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "plugin_id": self.manifest.id,
                "component_id": component_id,
                "name_zh": def.name_zh,
                "name_en": def.name_en,
                "version": ctx.branding.version,
                "enabled": true,
            }))?,
        )?;
        files.push(marker_rel);
        Ok(files)
    }

    fn after_install(&self, _ctx: &PluginContext<'_>, receipt: &InstalledReceipt) -> Result<()> {
        if let Some(hook) = &self.manifest.hooks.after_install {
            self.invoke_hook("after_install", hook, receipt)?;
        }
        Ok(())
    }

    fn before_uninstall(&self, receipt: &InstalledReceipt) -> Result<()> {
        if let Some(hook) = &self.manifest.hooks.before_uninstall {
            self.invoke_hook("before_uninstall", hook, receipt)?;
        }
        Ok(())
    }

    fn uninstall_component(
        &self,
        component_id: &str,
        receipt: &InstalledReceipt,
    ) -> Result<()> {
        if let Some(def) = self.find_component(component_id) {
            let subdir = def
                .target_subdir
                .clone()
                .unwrap_or_else(|| format!("extensions/{component_id}"));
            let target = receipt.install_dir.join(subdir);
            if target.is_dir() {
                let _ = std::fs::remove_dir_all(target);
            }
        }
        Ok(())
    }

    fn after_uninstall(&self, receipt: &InstalledReceipt) -> Result<()> {
        if let Some(hook) = &self.manifest.hooks.after_uninstall {
            self.invoke_hook("after_uninstall", hook, receipt)?;
        }
        Ok(())
    }

    fn rollback(&self, options: &InstallOptions) -> Result<()> {
        if let Some(hook) = &self.manifest.hooks.rollback {
            self.invoke_hook("rollback", hook, options)?;
        }
        Ok(())
    }
}
