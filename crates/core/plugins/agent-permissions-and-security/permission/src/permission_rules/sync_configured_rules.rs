//! 让各个工作目录里来自配置的规则与配置保持一致，并记住已经加载过规则的工作目录。
//! 全局来源的配置（用户配置等）变化时刷新所有已加载的工作目录；项目配置变化时只刷新该项目的目录。
use super::{
    load_permission_rules::sync_configured_permission_rules,
    manage_permission_rules::ManagePermissionRules,
};
use crate::contracts::permission::{PermissionError, PermissionFuture};
use crate::contracts::permission_rules::PermissionRuleSource;
use crate::permission_evaluate::check_path_in_working_directory::normalize_path;
use crate::permission_evaluate::config::ReadPermissionSettings;
use configuration_and_feature_flags_contracts::services::{ChangeTarget, SettingsChange};
use configuration_and_feature_flags_contracts::settings::ConfigSource;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, atomic::AtomicBool};

/// 某个工作目录第一次参与判断前要执行的加载动作。
/// 入参是工作目录；返回的执行过程不借用入参。
pub type LoadDirectoryHook = Arc<dyn Fn(String) -> PermissionFuture<'static, ()> + Send + Sync>;

/// 配置来源属于某个项目（项目配置、项目本地配置），还是对所有会话生效的全局来源。
pub fn is_project_settings_source(source: ConfigSource) -> bool {
    matches!(source, ConfigSource::Project | ConfigSource::Local)
}

/// 已经加载过配置规则的工作目录，以及刷新它们需要用到的对象。
pub struct SyncConfiguredPermissionRules {
    rules: Arc<ManagePermissionRules>,
    read_settings: Arc<dyn ReadPermissionSettings>,
    bypass_disabled: Arc<AtomicBool>,
    directories: Mutex<HashSet<PathBuf>>,
}

impl SyncConfiguredPermissionRules {
    /// 创建加载器；bypass 的禁用设置在每次读取配置时更新。
    pub fn new(
        rules: Arc<ManagePermissionRules>,
        read_settings: Arc<dyn ReadPermissionSettings>,
        bypass_disabled: Arc<AtomicBool>,
    ) -> Self {
        Self {
            rules,
            read_settings,
            bypass_disabled,
            directories: Mutex::new(HashSet::new()),
        }
    }

    /// 某个工作目录第一次参与判断时加载它的配置规则；之后由配置变更通知负责刷新。
    pub fn load_directory(self: &Arc<Self>, directory: String) -> PermissionFuture<'static, ()> {
        let rule_sync = Arc::clone(self);
        Box::pin(async move {
            if directory.is_empty() {
                return Ok(());
            }
            let directory = PathBuf::from(directory);
            let fresh = rule_sync
                .directories
                .lock()
                .map_err(|_| {
                    PermissionError::StoreFailure("loaded directories are unavailable".into())
                })?
                .insert(directory.clone());
            if !fresh {
                return Ok(());
            }
            // 加载失败时不在已加载目录里保留记录，下次判断会重新加载。
            if let Err(error) = rule_sync.sync(Some(&directory)).await {
                if let Ok(mut directories) = rule_sync.directories.lock() {
                    directories.remove(&directory);
                }
                return Err(error);
            }
            Ok(())
        })
    }

    /// 读取一个工作目录的配置，刷新它的规则和 bypass 的禁用设置。
    async fn sync(&self, directory: Option<&Path>) -> Result<(), PermissionError> {
        // 读取失败时按空配置处理：规则被清空，bypass 的禁用设置保持原值。
        // 清空会让拒绝规则一起消失，这是需要修复的状态，必须留下记录。
        let settings = match self.read_settings.read_permission_settings(directory).await {
            Ok(settings) => settings,
            Err(_) => {
                agent_telemetry::event!(Error, "permission_settings_read_failed_rules_cleared");
                tracing::error!(
                    target: crate::LOG_TARGET,
                    scope = if directory.is_some() { "workspace" } else { "default" },
                    "permission_settings_read_failed_rules_cleared"
                );
                Default::default()
            }
        };
        self.bypass_disabled.store(
            settings.disable_bypass_permissions,
            std::sync::atomic::Ordering::SeqCst,
        );
        sync_configured_permission_rules(&self.rules, &settings, directory).await?;
        Ok(())
    }

    /// 已加载过规则的工作目录。
    fn loaded_directories(&self) -> Result<Vec<PathBuf>, PermissionError> {
        Ok(self
            .directories
            .lock()
            .map_err(|_| {
                PermissionError::StoreFailure("loaded directories are unavailable".into())
            })?
            .iter()
            .cloned()
            .collect())
    }

    /// 配置发生变化后的刷新：全局来源刷新所有已加载的工作目录，项目来源只刷新该项目的目录。
    /// 还没有加载过规则的工作目录不用刷新，它们第一次参与判断时会读到最新的配置。
    pub async fn reload_changed_settings(
        &self,
        change: &SettingsChange,
    ) -> Result<(), PermissionError> {
        let ChangeTarget::SettingsLayer(source) = &change.target else {
            return Ok(());
        };
        let directories = self.loaded_directories()?;
        let targets: Vec<PathBuf> = if is_project_settings_source(*source) {
            // 项目配置只影响该项目：通知里带项目目录时只刷新该项目下的工作目录，
            // 否则刷新全部已加载的工作目录（每个目录读取的是自己的配置，结果仍只影响该项目）。
            // 比较前统一规范化路径：通知里的目录可能带 Windows 的 `\\?\` 前缀，大小写也可能不同。
            match change
                .project_root
                .as_ref()
                .map(|root| normalize_path(root))
            {
                Some(root) => directories
                    .into_iter()
                    .filter(|directory| {
                        let directory = normalize_path(directory);
                        directory == root || directory.starts_with(&root)
                    })
                    .collect(),
                None => directories,
            }
        } else {
            directories
        };
        if targets.is_empty() {
            // 还没有工作目录加载过规则：仍然读取一次配置，让 bypass 的禁用设置保持最新。
            return self.sync(None).await;
        }
        let mut first_error = None;
        for directory in targets {
            if let Err(error) = self.sync(Some(&directory)).await
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// 通过规则接口增删规则后的刷新，按规则所属的来源决定刷新范围。
    pub async fn reload_rule_source(
        &self,
        source: PermissionRuleSource,
        directory: Option<&Path>,
    ) -> Result<(), PermissionError> {
        let global =
            match crate::permission_evaluate::write_permission_settings::config_source_of(source) {
                Some(config_source) => !is_project_settings_source(config_source),
                None => true,
            };
        if global {
            for directory in self.loaded_directories()? {
                self.sync(Some(&directory)).await?;
            }
            return Ok(());
        }
        // 项目配置只影响该项目；这个目录之前没有加载过规则时，先把它记为已加载。
        let directory = directory
            .filter(|directory| !directory.as_os_str().is_empty())
            .map(Path::to_path_buf);
        let directory = match directory {
            Some(directory) => directory,
            // 没有工作目录时按默认目录读取配置。
            None => return self.sync(None).await,
        };
        self.directories
            .lock()
            .map_err(|_| {
                PermissionError::StoreFailure("loaded directories are unavailable".into())
            })?
            .insert(directory.clone());
        self.sync(Some(&directory)).await
    }
}
