//! 工作流的工作区布局：脚本发现根与产物根都从这里推导。
//!
//! 约定沿用品牌目录：用户级脚本在 `<config_home>/workflows`，项目级脚本在
//! `<project_root>/.codeagent-config/workflows`；运行产物在
//! `<config_home>/projects/<sanitized-project>/workflows/<runId>/`，不落进项目仓库。

use std::path::{Path, PathBuf};

use workflow_contracts::{DiscoveryRoot, WorkflowSource};

/// 一次装配钉住的工作区布局。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceLayout {
    /// 用户级配置根（`CODEAGENT_CONFIG_HOME` 或 `~/.codeagent-config`）。
    config_home: PathBuf,
    /// 当前项目根。
    project_root: PathBuf,
}

impl WorkspaceLayout {
    /// 用配置根与项目根构造布局。
    pub fn new(config_home: impl Into<PathBuf>, project_root: impl Into<PathBuf>) -> Self {
        Self {
            config_home: config_home.into(),
            project_root: project_root.into(),
        }
    }

    /// 用户级配置根。
    pub fn config_home(&self) -> &Path {
        &self.config_home
    }

    /// 当前项目根。
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    /// 项目级产物目录：`<config_home>/projects/<sanitized-project>`。
    pub fn storage_root(&self) -> PathBuf {
        self.config_home
            .join("projects")
            .join(sanitize_path(&self.project_root))
    }

    /// 运行目录的父目录：`<storage_root>/workflows`。
    pub fn runs_root(&self) -> PathBuf {
        self.storage_root().join("workflows")
    }

    /// 脚本发现根，按优先级从低到高排列。
    pub fn discovery_roots(&self) -> Vec<DiscoveryRoot> {
        vec![
            DiscoveryRoot::new(WorkflowSource::User, self.config_home.join("workflows")),
            DiscoveryRoot::new(
                WorkflowSource::Project,
                self.project_root
                    .join(".codeagent-config")
                    .join("workflows"),
            ),
        ]
    }
}

/// 把工作目录净化成单段目录名：保留 ASCII 字母数字、`_` 与 `-`，其余替换为 `-`。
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
