//! Built-in Core runtime plugin (`codeagent.core`): extracts core.zip or copies core/ assets.

use crate::payload::extract_zip_safe;
use installer_plugin_api::{ComponentSpec, InstallerError, InstallerPlugin, PluginContext, Result};
use std::fs;
use std::path::Path;
use walkdir::WalkDir;

pub const CORE_COMPONENT_ID: &str = "core";

/// Built-in plugin responsible for deploying the core CodeAgent binaries and bridge.
pub struct CoreRuntimePlugin {
    pub size_mb_override: Option<f64>,
}

impl Default for CoreRuntimePlugin {
    fn default() -> Self {
        Self {
            size_mb_override: None,
        }
    }
}

impl InstallerPlugin for CoreRuntimePlugin {
    fn id(&self) -> &str {
        "codeagent.core"
    }

    fn display_name(&self) -> &str {
        "CodeAgent Core Runtime"
    }

    fn priority(&self) -> i32 {
        0
    }

    fn components(&self) -> Vec<ComponentSpec> {
        let b = installer_plugin_api::ProductBranding::default();
        vec![ComponentSpec {
            id: CORE_COMPONENT_ID.to_string(),
            name_zh: b.core_component_name_zh,
            name_en: b.core_component_name_en,
            desc_zh: b.core_component_desc_zh,
            desc_en: b.core_component_desc_en,
            size_mb: self.size_mb_override.unwrap_or(b.core_size_mb),
            required: true,
            default_selected: true,
            payload_path: Some("core.zip".to_string()),
            source_plugin_id: self.id().to_string(),
            env_vars: Default::default(),
        }]
    }

    fn install_component(
        &self,
        component_id: &str,
        ctx: &PluginContext<'_>,
    ) -> Result<Vec<String>> {
        if component_id != CORE_COMPONENT_ID {
            return Ok(Vec::new());
        }

        let install_dir = &ctx.options.install_dir;
        let core_zip = ctx.payload_dir.join("core.zip");
        let core_dir = ctx.payload_dir.join("core");

        let mut installed = if core_zip.is_file() {
            extract_zip_safe(&core_zip, install_dir)?
        } else if core_dir.is_dir() {
            copy_dir_recursive(&core_dir, install_dir)?
        } else {
            return Err(InstallerError::PayloadVerification(format!(
                "missing core payload (`core.zip` or `core/`) under {}",
                ctx.payload_dir.display()
            )));
        };

        // Ensure install.complete marker exists (aligned with AgentCore conventions).
        let marker = install_dir.join("install.complete");
        fs::write(&marker, format!("version={}\n", ctx.branding.version))?;
        installed.push("install.complete".to_string());

        Ok(installed)
    }
}

fn copy_dir_recursive(src: &Path, dest: &Path) -> Result<Vec<String>> {
    let mut files = Vec::new();
    for entry in WalkDir::new(src).into_iter().filter_map(|e| e.ok()) {
        let rel = entry
            .path()
            .strip_prefix(src)
            .map_err(|e| InstallerError::Io(std::io::Error::new(std::io::ErrorKind::Other, e)))?;
        if rel.as_os_str().is_empty() {
            continue;
        }
        let target = dest.join(rel);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&target)?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(entry.path(), &target)?;
            files.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(files)
}
