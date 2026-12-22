//! file-backup 的 Settings 键、读取口径与解析结果。
//!
//! - [`SETTINGS_FILE_CHECKPOINTING_ENABLED`] 由 configuration-and-feature-flags 插件的
//!   settings catalog 声明，本插件**只读不声明**；配置总表把它列为 `.cac.json` 行为键
//!   （`system_spec/内核/基础设施/系统设计-内核-基础设施-配置管理-配置总表.md` L308）。
//! - [`SETTINGS_FILE_HISTORY_DIR`] **在配置总表里没有对应条目**，因此本插件不注册、也不臆造
//!   声明：见下方 `BLOCKED(design)` 说明。
//!
//! 读取用用户级 Settings 层（[`SettingsProvider::read_user`]）：检查点开关是本机用户在
//! `~/.cac.json` 里配置的项，与会话工作目录无关，不需要绑定工作区。

use std::path::{Path, PathBuf};

use configuration_and_feature_flags_contracts::services::SettingsProvider;
use configuration_and_feature_flags_contracts::settings::{Document, SettingsValue};

use super::backup_files::{env_backup_root, resolve_backup_root as resolve_root};

/// 日志 target（与 file-backup 其余模块同一口径）。
const LOG_TARGET: &str = "codeagent_file_backup";

/// 文件检查点总开关的 Settings 键（缺省开启，只有显式 `false` 才关闭）。
///
/// 声明点在 configuration-and-feature-flags 的 settings catalog；本插件不声明、不修改它。
pub const SETTINGS_FILE_CHECKPOINTING_ENABLED: &str = "fileCheckpointingEnabled";

/// 备份根目录的 Settings 键。
///
/// `BLOCKED(design: 配置总表无备份目录键)`：`配置总表` 的 settings.json 89 个顶层项与
/// `.cac.json` 用户级可配字段里都没有「备份目录」这一类键（唯一相关的是
/// `fileCheckpointingEnabled`，L308/L3363 只讲总开关）。键名与读取口径沿用本仓历史实现，
/// 未向配置域注册——未注册的键不会出现在生效配置里，读取点恒为 `None`，备份根目录回退
/// 环境变量与 `<data-dir>/file-history`。**需要设计侧补键**后再接线声明，不自行命名。
pub const SETTINGS_FILE_HISTORY_DIR: &str = "fileHistoryDir";

/// file-backup 从 Settings 读到的配置；键缺失（或类型不符）即为 `None`。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileBackupSettings {
    /// `fileCheckpointingEnabled`：未配置时按 `true` 处理。
    pub checkpointing_enabled: Option<bool>,
    /// `fileHistoryDir`：备份根目录的显式配置，未配置为 `None`。
    pub history_dir: Option<PathBuf>,
}

impl FileBackupSettings {
    /// 从生效配置的文档视图读取两个键。
    ///
    /// 类型不符（例如字符串写成了数字）按「未配置」处理，不把无效值当配置用；空串的目录同样
    /// 按未配置处理，避免把空路径当成当前目录。
    pub fn from_document(values: &Document) -> Self {
        Self {
            checkpointing_enabled: values
                .get(SETTINGS_FILE_CHECKPOINTING_ENABLED)
                .and_then(SettingsValue::as_bool),
            history_dir: values
                .get(SETTINGS_FILE_HISTORY_DIR)
                .and_then(SettingsValue::as_str)
                .map(str::trim)
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from),
        }
    }

    /// 备份根目录的显式配置视图。
    pub fn backup_root(&self) -> Option<&Path> {
        self.history_dir.as_deref()
    }
}

/// 读取用户级 Settings 里的 file-backup 配置。
///
/// 设置服务不可用、层缺失或读取失败都返回 `None`：调用方按「未配置」处理（检查点开启、备份
/// 根目录回落到环境变量与系统临时目录），不因为读不到设置而关掉文件历史。读取失败只记一条
/// warn（固定句式，不带路径）。
pub async fn read_settings(provider: &SettingsProvider) -> Option<FileBackupSettings> {
    let layer = match provider.read_user().await {
        Ok(layer) => layer,
        Err(_) => {
            agent_telemetry::event!(Warn, "file_backup_settings_read_failed");
            tracing::warn!(target: LOG_TARGET, "file_backup_settings_read_failed");
            return None;
        }
    };
    layer.values.as_ref().map(FileBackupSettings::from_document)
}

/// 备份根目录的来源，只用于诊断日志（不记录路径本身）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupRootSource {
    /// 插件输入 `FileBackupConfig::backup_root`。
    Config,
    /// Settings 的 `fileHistoryDir`。
    Settings,
    /// `CODEAGENT3_FILE_HISTORY_DIR`。
    Environment,
    /// 缺省值：与文件历史数据库同目录的 `file-history`（生产上是 `<data-dir>/file-history`）。
    DataDir,
}

impl BackupRootSource {
    /// 日志用的稳定名称（小写下划线，不含路径）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Config => "config",
            Self::Settings => "settings",
            Self::Environment => "environment",
            Self::DataDir => "data_dir",
        }
    }
}

/// 装配时解析备份根目录与其来源：显式配置（插件输入 > Settings 键）> 环境变量 >
/// `<data-dir>/file-history`。
///
/// 插件输入压过 Settings 键：挂载方给出的路径是部署级决定（数据目录），用户级设置只在挂载方
/// 留空时生效。`db_path` 是文件历史数据库的解析结果，缺省备份根目录与它同目录。相对路径原样
/// 返回，由调用方保证路径可写。
pub fn resolve_backup_root_with_settings(
    config_root: Option<&Path>,
    settings: Option<&FileBackupSettings>,
    db_path: &Path,
) -> (std::path::PathBuf, BackupRootSource) {
    if let Some(root) = config_root {
        return (resolve_root(Some(root), db_path), BackupRootSource::Config);
    }
    if let Some(root) = settings.and_then(FileBackupSettings::backup_root) {
        return (
            resolve_root(Some(root), db_path),
            BackupRootSource::Settings,
        );
    }
    if let Some(root) = env_backup_root() {
        return (
            resolve_root(Some(&root), db_path),
            BackupRootSource::Environment,
        );
    }
    (resolve_root(None, db_path), BackupRootSource::DataDir)
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/file_backup/settings.rs"]
mod tests;
