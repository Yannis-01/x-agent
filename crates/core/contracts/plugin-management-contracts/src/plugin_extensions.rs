//! 插件扩展脚本的契约：已启用插件的 `extensions/` 脚本登记到扩展 sidecar。
//!
//! 这里的插件扩展指目录型插件安装目录下 `extensions/` 里的脚本，与旧的用户级、
//! 项目级、`extensions.json` 与 npm 扩展是两类来源。契约只回答“有哪些脚本需要
//! 装载、结果如何汇报”；脚本的发现、身份推导、装载与清理由扩展 sidecar 侧的
//! 后端实现。

use crate::plugins::PluginScope;
use cordis_rs::Service;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

/// 尝试规范化扩展版本：`1.0` 与 `1` 补齐为三段，保留预发布与构建元数据。
pub fn try_normalize_extension_version(version: &str) -> Result<String, String> {
    let trimmed = version.trim();
    if let Ok(parsed) = semver::Version::parse(trimmed) {
        return Ok(parsed.to_string());
    }
    let parts: Vec<&str> = trimmed.split('.').collect();
    if !parts.is_empty()
        && parts.len() < 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return Ok(format!(
            "{}.{}.{}",
            parts.first().copied().unwrap_or("0"),
            parts.get(1).copied().unwrap_or("0"),
            parts.get(2).copied().unwrap_or("0")
        ));
    }
    Err(format!("\"{version}\" is not a semantic version"))
}

/// 规范化扩展版本；无法解析时回退 `0.0.0`。
pub fn normalize_extension_version(version: &str) -> String {
    try_normalize_extension_version(version).unwrap_or_else(|_| "0.0.0".to_owned())
}

#[cfg(test)]
mod version_tests {
    use super::{normalize_extension_version, try_normalize_extension_version};

    #[test]
    fn short_versions_are_padded() {
        assert_eq!(normalize_extension_version("1"), "1.0.0");
        assert_eq!(normalize_extension_version("1.2"), "1.2.0");
    }

    #[test]
    fn prerelease_and_build_metadata_are_preserved() {
        assert_eq!(
            normalize_extension_version("1.0.0-alpha.1+build.5"),
            "1.0.0-alpha.1+build.5"
        );
        assert_eq!(
            normalize_extension_version("1.0.0+build.5"),
            "1.0.0+build.5"
        );
    }

    #[test]
    fn invalid_version_falls_back_to_zero() {
        assert_eq!(normalize_extension_version("not-a-version"), "0.0.0");
        assert!(try_normalize_extension_version("not-a-version").is_err());
    }
}

/// 一次扩展处理里失败发生的阶段。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PluginExtensionStage {
    /// 发现或路径校验失败。
    Scan,
    /// 登记失败。
    Register,
    /// 单元拒绝装载。
    Load,
    /// 单元拒绝卸载。
    Unload,
}

impl PluginExtensionStage {
    /// 与报告和日志里的写法一致。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Scan => "scan",
            Self::Register => "register",
            Self::Load => "load",
            Self::Unload => "unload",
        }
    }
}

/// 一个已启用插件的安装：它的 `extensions/` 目录是扩展脚本的来源。
///
/// 身份由（插件名、规范化版本、市场、安装范围、项目目录、安装根目录）决定；
/// 单个脚本的身份再由它在这份安装里的相对路径补全。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginExtensionSource {
    /// 插件的标识，形式是 `名称@市场`。
    pub plugin_id: String,
    /// 清单里的插件名称。
    pub plugin: String,
    /// 规范化后的版本；安装记录优先，其次是清单版本，最后是 `0.0.0`。
    pub version: String,
    /// 插件所在的市场。
    pub marketplace: String,
    /// 安装的范围。
    pub scope: PluginScope,
    /// 项目级和项目本地的安装所绑定的项目目录；用户级与内置插件是 `None`。
    pub project: Option<PathBuf>,
    /// 插件的安装根目录。
    pub root: PathBuf,
}

/// 一个扩展脚本的失败：身份、阶段与原因。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginExtensionFailure {
    /// 扩展脚本的完整插件 ID（`plugin-extension:...`）。
    pub plugin_id: String,
    /// 插件名称。
    pub plugin: String,
    /// 插件的版本。
    pub version: String,
    /// 插件所在的市场。
    pub marketplace: String,
    /// 安装范围的字符串写法。
    pub scope: String,
    /// 扩展文件的相对路径。
    pub file: String,
    /// 失败的阶段。
    pub stage: PluginExtensionStage,
    /// 失败的原因。
    pub reason: String,
}

/// 一次扩展 reconcile 的结果。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PluginExtensionReport {
    /// 本次新登记成功的脚本数。
    pub registered: u64,
    /// 本次清理成功的脚本数。
    pub removed: u64,
    /// 因为超过数量或深度限制而跳过的脚本数。
    pub skipped: u64,
    /// 每个失败脚本身份与原因。
    pub failures: Vec<PluginExtensionFailure>,
}

/// 扩展处理的一次异步调用。
pub type PluginExtensionFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 扩展 sidecar 侧的后端端口：按来源清单对齐索引，登记新出现的脚本、清理
/// 不再启用的脚本，并汇报结果。
pub trait PluginExtensionBackend: Send + Sync + 'static {
    /// 让扩展集合与 `sources` 一致。单个扩展的失败只进入报告，不影响其余扩展。
    fn reconcile<'a>(
        &'a self,
        sources: &'a [PluginExtensionSource],
    ) -> PluginExtensionFuture<'a, PluginExtensionReport>;
}

/// 插件扩展的 Service 槽，Service 名是 [`PluginExtensionService::NAME`]。
#[derive(Clone)]
pub struct PluginExtensionService(Arc<dyn PluginExtensionBackend>);

impl PluginExtensionService {
    /// 用一个后端建立 Service 槽。
    pub fn new(backend: impl PluginExtensionBackend) -> Self {
        Self(Arc::new(backend))
    }

    /// 让扩展集合与已启用的插件实例一致。
    pub async fn reconcile(&self, sources: &[PluginExtensionSource]) -> PluginExtensionReport {
        self.0.reconcile(sources).await
    }
}

impl Service for PluginExtensionService {
    const NAME: &'static str = "codeagent.plugin.extensions";
}
