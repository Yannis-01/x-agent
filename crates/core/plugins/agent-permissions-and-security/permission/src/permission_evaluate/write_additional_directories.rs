//! 通过配置模块读写用户级配置文件里的额外工作目录（permissions.additionalDirectories）。
//! 接口持久化添加或删除的目录只写用户级配置；项目级、本地级等配置只能手工编辑。
use crate::contracts::permission::PermissionError;
use configuration_and_feature_flags_contracts::services::{SettingsProvider, SettingsWriter};
use configuration_and_feature_flags_contracts::settings::{
    ConfigRead, ConfigSource, SettingsEdit, SettingsError, SettingsValue, WorkspaceBinding,
    WritableSource,
};
use std::path::{Path, PathBuf};

/// 配置里的键名。
const KEY: &str = "additionalDirectories";

/// 配置模块返回的错误：由请求内容引起的按参数错误返回，其余按存储故障处理。
fn settings_error(error: SettingsError) -> PermissionError {
    match error {
        SettingsError::InvalidRequest(_)
        | SettingsError::InvalidTarget(_)
        | SettingsError::SourceSyntax(_) => PermissionError::InvalidRequest(error.to_string()),
        _ => PermissionError::StoreFailure(error.to_string()),
    }
}

/// 配置里额外工作目录一层的读取结果：原始字符串、这一层的版本号和它所在的工作区绑定。
struct UserLayer {
    directories: Vec<String>,
    workspace: configuration_and_feature_flags_contracts::services::BoundWorkspace,
    hash: configuration_and_feature_flags_contracts::settings::LayerHash,
}

/// 用户级配置文件里额外工作目录的读取和写入。
pub struct SettingsAdditionalDirectoryWriter {
    provider: SettingsProvider,
    writer: SettingsWriter,
}

impl SettingsAdditionalDirectoryWriter {
    /// 使用配置模块发布的读写服务创建。
    pub fn new(provider: SettingsProvider, writer: SettingsWriter) -> Self {
        Self { provider, writer }
    }

    /// 读取用户级配置里的额外工作目录。用户级配置对所有工作目录都相同，绑定目录只用于定位配置。
    pub async fn read(&self, directory: Option<&Path>) -> Result<Vec<String>, PermissionError> {
        Ok(self.user_layer(directory).await?.directories)
    }

    /// 把一个目录追加到用户级配置；按规范化后的路径比较，已经存在时不重复写入。
    pub async fn add(&self, directory: Option<&Path>, path: &Path) -> Result<(), PermissionError> {
        {
            let mut layer = self.user_layer(directory).await?;
            if layer
                .directories
                .iter()
                .any(|saved| same_directory(Path::new(saved), path))
            {
                return Ok(());
            }
            layer.directories.push(path.to_string_lossy().into_owned());
            self.replace(&layer).await
        }
    }

    /// 从用户级配置里移除一个目录；按规范化后的路径比较。
    pub async fn remove(
        &self,
        directory: Option<&Path>,
        path: &Path,
    ) -> Result<(), PermissionError> {
        let mut layer = self.user_layer(directory).await?;
        layer
            .directories
            .retain(|saved| !same_directory(Path::new(saved), path));
        self.replace(&layer).await
    }

    async fn user_layer(&self, directory: Option<&Path>) -> Result<UserLayer, PermissionError> {
        let directory = super::write_permission_settings::settings_directory(directory);
        let workspace = self
            .provider
            .bind_workspace(WorkspaceBinding {
                root: directory.clone(),
                directory,
                enabled_sources: None,
                flag_document: None,
            })
            .await
            .map_err(settings_error)?;
        let read = self
            .provider
            .read_config(&workspace, Some(ConfigSource::User))
            .await
            .map_err(settings_error)?;
        let ConfigRead::Layer(view) = read else {
            return Err(PermissionError::StoreFailure(
                "user settings layer is not readable".into(),
            ));
        };
        let Some(hash) = view.layer.hash else {
            return Err(PermissionError::StoreFailure(
                "user settings layer has no hash".into(),
            ));
        };
        let mut directories = Vec::new();
        if let Some(values) = view.layer.values
            && let Ok(value) = serde_json::to_value(&values)
            && let Some(items) = value
                .get("permissions")
                .and_then(|permissions| permissions.get(KEY))
                .and_then(serde_json::Value::as_array)
        {
            directories.extend(
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned)),
            );
        }
        Ok(UserLayer {
            directories,
            workspace,
            hash,
        })
    }

    /// 用一份完整的目录列表替换用户级配置里的这一项。
    async fn replace(&self, layer: &UserLayer) -> Result<(), PermissionError> {
        let edits = [SettingsEdit::Set {
            path: format!("permissions.{KEY}"),
            value: SettingsValue::from(serde_json::json!(layer.directories)),
        }];
        self.writer
            .write_fields(
                &layer.workspace,
                configuration_and_feature_flags_contracts::settings::WriteFields::edits(
                    WritableSource::User,
                    layer.hash,
                    edits.to_vec(),
                ),
            )
            .await
            .map_err(settings_error)?;
        Ok(())
    }
}

/// 两个路径是否指向同一个目录：规范化后比较，不要求目录存在。
pub(super) fn same_directory(left: &Path, right: &Path) -> bool {
    super::check_path_in_working_directory::normalize_path(left)
        == super::check_path_in_working_directory::normalize_path(right)
}

/// 去掉路径两端的空白；不是绝对路径时按参数错误返回。
pub(super) fn absolute_directory(path: &Path) -> Result<PathBuf, PermissionError> {
    let text = path.to_string_lossy();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(PermissionError::EmptyDirectoryPath);
    }
    if !Path::new(trimmed).is_absolute() {
        return Err(PermissionError::InvalidRequest(
            "additional working directory must be an absolute path".into(),
        ));
    }
    Ok(PathBuf::from(trimmed))
}
