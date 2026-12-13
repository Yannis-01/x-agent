//! Built-in optional components (`browser`, `semantic`, `sandbox`, `docparse`).

use crate::payload::extract_zip_safe;
use installer_plugin_api::{ComponentSpec, InstalledReceipt, InstallerPlugin, PluginContext, Result};
use std::collections::HashMap;
use std::fs;

/// Built-in plugin providing optional extension modules.
#[derive(Default)]
pub struct OptionalComponentsPlugin {
    pub size_overrides_mb: HashMap<String, f64>,
}

impl InstallerPlugin for OptionalComponentsPlugin {
    fn id(&self) -> &str {
        "codeagent.extensions"
    }

    fn display_name(&self) -> &str {
        "CodeAgent Optional Extensions"
    }

    fn components(&self) -> Vec<ComponentSpec> {
        let mut items = vec![
            ComponentSpec {
                id: "browser".to_string(),
                name_zh: "浏览器自动化".to_string(),
                name_en: "Browser Automation".to_string(),
                desc_zh: "集成无头 Chromium 驱动，支持网页抓取、DOM 调试与端到端测试".to_string(),
                desc_en: "Headless Chromium for web scraping, DOM debugging and end-to-end tests".to_string(),
                size_mb: 86.4,
                required: false,
                default_selected: true,
                payload_path: Some("components/browser.zip".to_string()),
                source_plugin_id: self.id().to_string(),
            },
            ComponentSpec {
                id: "semantic".to_string(),
                name_zh: "语义索引".to_string(),
                name_en: "Semantic Indexing".to_string(),
                desc_zh: "本地向量检索引擎，为大型代码库提供毫秒级跨文件语义定位".to_string(),
                desc_en: "Local vector search for millisecond-scale lookup across large codebases".to_string(),
                size_mb: 45.8,
                required: false,
                default_selected: true,
                payload_path: Some("components/semantic.zip".to_string()),
                source_plugin_id: self.id().to_string(),
            },
            ComponentSpec {
                id: "sandbox".to_string(),
                name_zh: "隔离执行".to_string(),
                name_en: "Sandboxed Execution".to_string(),
                desc_zh: "轻量级本地沙箱环境，安全运行 Agent 生成的 Shell 与测试脚本".to_string(),
                desc_en: "A lightweight local sandbox for agent-generated shell scripts and tests".to_string(),
                size_mb: 64.2,
                required: false,
                default_selected: false,
                payload_path: Some("components/sandbox.zip".to_string()),
                source_plugin_id: self.id().to_string(),
            },
            ComponentSpec {
                id: "docparse".to_string(),
                name_zh: "文档解析".to_string(),
                name_en: "Document Parsing".to_string(),
                desc_zh: "内置 PDF、Markdown 与 Office 文档离线结构化提取能力".to_string(),
                desc_en: "Extract structured content from PDF, Markdown and Office files offline".to_string(),
                size_mb: 28.5,
                required: false,
                default_selected: false,
                payload_path: Some("components/docparse.zip".to_string()),
                source_plugin_id: self.id().to_string(),
            },
        ];

        for item in &mut items {
            if let Some(mb) = self.size_overrides_mb.get(&item.id) {
                item.size_mb = *mb;
            }
        }
        items
    }

    fn install_component(
        &self,
        component_id: &str,
        ctx: &PluginContext<'_>,
    ) -> Result<Vec<String>> {
        let Some(spec) = self.components().into_iter().find(|c| c.id == component_id) else {
            return Ok(Vec::new());
        };

        let ext_rel_dir = format!("extensions/{component_id}");
        let ext_abs_dir = ctx.options.install_dir.join(&ext_rel_dir);
        fs::create_dir_all(&ext_abs_dir)?;

        let mut installed = Vec::new();
        if let Some(rel_zip) = &spec.payload_path {
            let zip_path = ctx.payload_dir.join(rel_zip);
            if zip_path.is_file() {
                for f in extract_zip_safe(&zip_path, &ext_abs_dir)? {
                    installed.push(format!("{ext_rel_dir}/{f}").replace('\\', "/"));
                }
            }
        }

        let manifest_rel = format!("{ext_rel_dir}/extension.json");
        let manifest_path = ctx.options.install_dir.join(&manifest_rel);
        let meta = serde_json::json!({
            "id": spec.id,
            "name_zh": spec.name_zh,
            "name_en": spec.name_en,
            "version": ctx.branding.version,
            "enabled": true,
        });
        fs::write(&manifest_path, serde_json::to_vec_pretty(&meta)?)?;
        installed.push(manifest_rel);

        Ok(installed)
    }

    fn uninstall_component(
        &self,
        component_id: &str,
        receipt: &InstalledReceipt,
    ) -> Result<()> {
        let ext_dir = receipt.install_dir.join("extensions").join(component_id);
        if ext_dir.is_dir() {
            let _ = fs::remove_dir_all(ext_dir);
        }
        Ok(())
    }
}
