//! Settings 读取与备份根目录来源解析的单元测试。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use configuration_and_feature_flags_contracts::services::{
    BoundWorkspace, SettingsBackend, SettingsFuture, SettingsProvider,
};
use configuration_and_feature_flags_contracts::settings::{
    ConfigLayer, ConfigRead, ConfigSource, Document, LayerStatus, Registration, SettingsError,
    SettingsValue, WorkspaceBinding, WorkspaceHandle, WriteFields, WriteResult,
};

use super::*;
use crate::codeagent::file_backup::FILE_HISTORY_DIR_ENV;

/// 构造一份生效配置文档。
fn document(entries: &[(&str, SettingsValue)]) -> Document {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_string(), value.clone()))
        .collect()
}

/// 两个键都能读出来：布尔开关与去空白的目录。
#[test]
fn document_reads_both_keys() {
    let values = document(&[
        (
            SETTINGS_FILE_CHECKPOINTING_ENABLED,
            SettingsValue::Bool(false),
        ),
        (
            SETTINGS_FILE_HISTORY_DIR,
            SettingsValue::String("  data/backups  ".to_string()),
        ),
    ]);
    let settings = FileBackupSettings::from_document(&values);
    assert_eq!(settings.checkpointing_enabled, Some(false));
    assert_eq!(settings.history_dir, Some(PathBuf::from("data/backups")));
    assert_eq!(settings.backup_root(), Some(Path::new("data/backups")));
}

/// 键缺失时都是「未配置」，调用方按缺省值工作。
#[test]
fn missing_keys_are_unconfigured() {
    let settings = FileBackupSettings::from_document(&Document::default());
    assert_eq!(settings, FileBackupSettings::default());
    assert_eq!(settings.backup_root(), None);
}

/// 类型不符或空目录不当配置用，避免把无效值带进路径解析。
#[test]
fn invalid_values_are_ignored() {
    let cases = [
        (
            "布尔键写成字符串",
            document(&[(
                SETTINGS_FILE_CHECKPOINTING_ENABLED,
                SettingsValue::String("false".to_string()),
            )]),
        ),
        (
            "目录键写成数组",
            document(&[(SETTINGS_FILE_HISTORY_DIR, SettingsValue::Array(Vec::new()))]),
        ),
        (
            "目录是空串",
            document(&[(
                SETTINGS_FILE_HISTORY_DIR,
                SettingsValue::String(String::new()),
            )]),
        ),
        (
            "目录只有空白",
            document(&[(
                SETTINGS_FILE_HISTORY_DIR,
                SettingsValue::String("   ".to_string()),
            )]),
        ),
        (
            "目录是 null",
            document(&[(SETTINGS_FILE_HISTORY_DIR, SettingsValue::Null)]),
        ),
    ];
    for (name, values) in cases {
        let settings = FileBackupSettings::from_document(&values);
        assert_eq!(settings.checkpointing_enabled, None, "{name}");
        assert_eq!(settings.history_dir, None, "{name}");
    }
}

/// 备份根目录来源优先级：插件输入 > Settings 键 > 环境变量 > `<数据目录>/file-history`。
#[test]
fn backup_root_source_priority() {
    let _environment = crate::support::env_lock::env_lock();
    let _guard = HistoryDirEnvGuard;
    let settings_root = FileBackupSettings {
        checkpointing_enabled: None,
        history_dir: Some(PathBuf::from("settings-root")),
    };
    let cases = [
        (
            "插件输入优先",
            Some(Path::new("config-root")),
            Some(&settings_root),
            Some("from-env"),
            (PathBuf::from("config-root"), BackupRootSource::Config),
        ),
        (
            "Settings 键次之",
            None,
            Some(&settings_root),
            Some("from-env"),
            (PathBuf::from("settings-root"), BackupRootSource::Settings),
        ),
        (
            "环境变量次之",
            None,
            None,
            Some("from-env"),
            (PathBuf::from("from-env"), BackupRootSource::Environment),
        ),
        (
            "都没有时落数据目录",
            None,
            None,
            None,
            (
                PathBuf::from("data-dir").join("file-history"),
                BackupRootSource::DataDir,
            ),
        ),
        (
            "Settings 存在但没有目录键",
            None,
            Some(&FileBackupSettings::default()),
            None,
            (
                PathBuf::from("data-dir").join("file-history"),
                BackupRootSource::DataDir,
            ),
        ),
    ];
    for (name, config_root, settings, env, expected) in cases {
        set_history_dir_env(env);
        assert_eq!(
            resolve_backup_root_with_settings(
                config_root,
                settings,
                &PathBuf::from("data-dir").join("file_history.db"),
            ),
            expected,
            "{name}"
        );
    }
}

/// 来源名称是稳定的小写标识，且不含路径。
#[test]
fn backup_root_source_names() {
    let cases = [
        (BackupRootSource::Config, "config"),
        (BackupRootSource::Settings, "settings"),
        (BackupRootSource::Environment, "environment"),
        (BackupRootSource::DataDir, "data_dir"),
    ];
    for (source, expected) in cases {
        assert_eq!(source.as_str(), expected);
    }
}

/// Settings 服务读得到用户层：两个键都生效。
#[test]
fn read_settings_uses_user_layer() {
    let layer = ConfigLayer {
        source: ConfigSource::UserLocal,
        status: LayerStatus::Included,
        values: Some(document(&[
            (
                SETTINGS_FILE_CHECKPOINTING_ENABLED,
                SettingsValue::Bool(false),
            ),
            (
                SETTINGS_FILE_HISTORY_DIR,
                SettingsValue::String("data".to_string()),
            ),
        ])),
        hash: None,
    };
    let provider = SettingsProvider::new(Arc::new(FakeBackend { layer: Some(layer) }));
    let settings = futures_executor::block_on(read_settings(&provider)).expect("设置可读");
    assert_eq!(settings.checkpointing_enabled, Some(false));
    assert_eq!(settings.history_dir, Some(PathBuf::from("data")));
}

/// 用户层缺失或读取失败按「未配置」处理，不关掉文件历史。
#[test]
fn read_settings_degrades_to_none() {
    let missing = SettingsProvider::new(Arc::new(FakeBackend {
        layer: Some(ConfigLayer {
            source: ConfigSource::UserLocal,
            status: LayerStatus::Missing,
            values: None,
            hash: None,
        }),
    }));
    assert!(futures_executor::block_on(read_settings(&missing)).is_none());
    let failing = SettingsProvider::new(Arc::new(FakeBackend { layer: None }));
    assert!(futures_executor::block_on(read_settings(&failing)).is_none());
}

/// 只实现「读用户层」的测试后端：`layer` 为 `None` 时模拟读取失败。
struct FakeBackend {
    layer: Option<ConfigLayer>,
}

impl FakeBackend {
    fn unavailable<T>() -> SettingsFuture<'static, T> {
        Box::pin(async { Err(SettingsError::Unavailable("not used in tests".to_string())) })
    }
}

impl SettingsBackend for FakeBackend {
    fn register_fields(&self, _registration: Registration) -> Result<(), SettingsError> {
        Ok(())
    }

    fn bind_workspace(&self, _binding: WorkspaceBinding) -> SettingsFuture<'_, BoundWorkspace> {
        Self::unavailable()
    }

    fn read_config<'a>(
        &'a self,
        _workspace: &'a WorkspaceHandle,
        _source: Option<ConfigSource>,
    ) -> SettingsFuture<'a, ConfigRead> {
        Self::unavailable()
    }

    fn write_fields<'a>(
        &'a self,
        _workspace: &'a WorkspaceHandle,
        _change: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        Self::unavailable()
    }

    fn write_fields_as<'a>(
        &'a self,
        _owner: &'a str,
        _workspace: &'a WorkspaceHandle,
        _change: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        Self::unavailable()
    }

    fn read_user(&self) -> SettingsFuture<'_, ConfigLayer> {
        let layer = self.layer.clone();
        Box::pin(async move {
            layer.ok_or_else(|| SettingsError::Unavailable("user settings unavailable".to_string()))
        })
    }
}

/// 备份根目录环境变量的用例守卫：用例结束清空本用例设置的变量。
struct HistoryDirEnvGuard;

impl Drop for HistoryDirEnvGuard {
    fn drop(&mut self) {
        // SAFETY: 用例持有 env_lock，守卫在用例结束时清空本用例设置的变量。
        unsafe { std::env::remove_var(FILE_HISTORY_DIR_ENV) };
    }
}

/// 设置或清除备份根目录环境变量。
fn set_history_dir_env(value: Option<&str>) {
    // SAFETY: 调用方持有 env_lock，环境变量只在本用例生命周期内被改写。
    unsafe {
        match value {
            Some(value) => std::env::set_var(FILE_HISTORY_DIR_ENV, value),
            None => std::env::remove_var(FILE_HISTORY_DIR_ENV),
        }
    }
}

/// 键缺失时回退环境变量：用户层在场但没有 `fileHistoryDir`，取 `CODEAGENT3_FILE_HISTORY_DIR`。
#[test]
fn missing_key_falls_back_to_environment() {
    let _environment = crate::support::env_lock::env_lock();
    let _guard = HistoryDirEnvGuard;
    set_history_dir_env(Some("from-env"));
    let settings = FileBackupSettings::from_document(&document(&[(
        SETTINGS_FILE_CHECKPOINTING_ENABLED,
        SettingsValue::Bool(true),
    )]));
    assert_eq!(settings.backup_root(), None);
    assert_eq!(
        resolve_backup_root_with_settings(
            None,
            Some(&settings),
            &PathBuf::from("data-dir").join("file_history.db"),
        ),
        (PathBuf::from("from-env"), BackupRootSource::Environment)
    );
}

/// 显式空串按「未设置」处理：不把空路径当成当前目录，仍回退环境变量。
#[test]
fn explicit_empty_string_behaves_as_unset() {
    let _environment = crate::support::env_lock::env_lock();
    let _guard = HistoryDirEnvGuard;
    set_history_dir_env(Some("from-env"));
    let empty = document(&[(
        SETTINGS_FILE_HISTORY_DIR,
        SettingsValue::String(String::new()),
    )]);
    let settings = FileBackupSettings::from_document(&empty);
    assert_eq!(settings.backup_root(), None, "空串不参与路径解析");
    assert_eq!(
        resolve_backup_root_with_settings(
            None,
            Some(&settings),
            &PathBuf::from("data-dir").join("file_history.db"),
        ),
        (PathBuf::from("from-env"), BackupRootSource::Environment)
    );
    // 没有环境变量时空串同样不成为配置：落到数据目录下的缺省值。
    set_history_dir_env(None);
    assert_eq!(
        resolve_backup_root_with_settings(
            None,
            Some(&settings),
            &PathBuf::from("data-dir").join("file_history.db"),
        ),
        (
            PathBuf::from("data-dir").join("file-history"),
            BackupRootSource::DataDir,
        )
    );
}
