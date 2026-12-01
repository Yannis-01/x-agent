use super::{Client, encode};
use crate::{ClientError, ConfigInfo, ConfigPatch};
use http::Method;
use serde_json::Value;

/// A project can be addressed by its registered workspace ID or a directory within that workspace.
pub enum ConfigTarget<'a> {
    Default,
    Workspace(&'a str),
    Directory(&'a str),
}

impl Client {
    /// Patch the project layer and return the merged public workspace settings.
    /// Device tokens require both `config:write` and `config:read`.
    pub async fn update_config(
        &self,
        target: ConfigTarget<'_>,
        patch: &ConfigPatch,
    ) -> Result<ConfigInfo, ClientError> {
        let path = match target {
            ConfigTarget::Default => "/api/v1/config".into(),
            ConfigTarget::Workspace(id) => format!("/api/v1/config?workspace={}", encode(id)),
            ConfigTarget::Directory(directory) => {
                format!("/api/v1/config?directory={}", encode(directory))
            }
        };
        self.transport
            .json(Method::PATCH, &path, Some(Value::Object(patch.clone())))
            .await
    }

    /// Read public global settings with the `config:read` scope.
    pub async fn global_config(&self) -> Result<ConfigInfo, ClientError> {
        self.transport
            .json(Method::GET, "/api/v1/global/config", None)
            .await
    }

    /// Patch global settings and return their public view.
    /// Device tokens require both `config:write` and `config:read`.
    pub async fn update_global_config(
        &self,
        patch: &ConfigPatch,
    ) -> Result<ConfigInfo, ClientError> {
        self.transport
            .json(
                Method::PATCH,
                "/api/v1/global/config",
                Some(Value::Object(patch.clone())),
            )
            .await
    }
}
