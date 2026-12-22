//! 信任状态的读写：经配置模块读写用户主目录下全局状态文件（`.cac.json`）的 `projects`。
//!
//! 信任状态与其他模块共用同一份全局状态文件。读取走配置模块合并后的用户层视图；写入用
//! 路径编辑只改动 `projects[目录键].hasTrustDialogAccepted`，其余字段由配置模块原样保留，
//! 加锁、原子写和变更通知也由它负责。

use super::{ACCEPTED_FIELD, TrustScope};
use crate::workspace::{TrustStore, WorkspaceError};
use configuration_and_feature_flags_contracts::settings::{
    ConfigLayer, Document, SettingsEdit, SettingsError, SettingsMutation,
};

/// 在配置模块中登记的身份；`projects` 由配置模块内置并允许共享读写。
pub(crate) const REGISTRANT: &str = "workspace_management";

impl TrustStore {
    /// 读取用户层配置中的 `projects`；文件不存在或没有 `projects` 时返回空对象。
    async fn projects(&self) -> Result<serde_json::Value, WorkspaceError> {
        let layer = self.layer().await?;
        Ok(projects_of(&layer.values))
    }

    /// 读取用户层配置，写入时用它的层哈希做并发校验。
    async fn layer(&self) -> Result<ConfigLayer, WorkspaceError> {
        self.provider.read_user().await.map_err(|error| {
            agent_telemetry::event!(Warn, "workspace_trust_settings_failed");
            tracing::warn!(
                target: crate::LOG_TARGET,
                error_type = settings_error_type(&error),
                operation = "read",
                "workspace_trust_settings_failed"
            );
            WorkspaceError::Unavailable
        })
    }

    /// 目录或它的任一上级目录是否已标记为信任。
    pub(crate) async fn is_trusted(&self, scope: &TrustScope) -> Result<bool, WorkspaceError> {
        let projects = self.projects().await?;
        for ancestor in scope.root.ancestors() {
            let key = ancestor.to_string_lossy().replace('\\', "/");
            if accepted(&projects, &key) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// 设置一个目录的信任标记；已经是目标状态时不写文件。
    pub(crate) async fn set_accepted(
        &self,
        key: &str,
        trusted: bool,
    ) -> Result<(), WorkspaceError> {
        let layer = self.layer().await?;
        if accepted(&projects_of(&layer.values), key) == trusted {
            return Ok(());
        }
        let written = self
            .writer
            .for_owner(REGISTRANT)
            .write_user(
                SettingsMutation::Edits(vec![SettingsEdit::SetPath {
                    segments: vec![
                        "projects".to_owned(),
                        key.to_owned(),
                        ACCEPTED_FIELD.to_owned(),
                    ],
                    value: trusted.into(),
                }]),
                Some(layer.hash.ok_or(WorkspaceError::Unavailable)?),
            )
            .await;
        if let Err(error) = &written {
            agent_telemetry::event!(Warn, "workspace_trust_settings_failed");
            tracing::warn!(
                target: crate::LOG_TARGET,
                error_type = settings_error_type(error),
                operation = "write",
                "workspace_trust_settings_failed"
            );
        }
        written.map(|_| ()).map_err(|_| WorkspaceError::Unavailable)
    }
}

/// 从用户层配置中取出 `projects`；缺失或类型不符时按空对象处理。
fn projects_of(values: &Option<Document>) -> serde_json::Value {
    let Some(values) = values else {
        return serde_json::Value::Object(Default::default());
    };
    match serde_json::to_value(values)
        .ok()
        .and_then(|value| value.get("projects").cloned())
    {
        Some(projects) if projects.is_object() => projects,
        _ => serde_json::Value::Object(Default::default()),
    }
}

/// `projects[key].hasTrustDialogAccepted` 是否为 `true`。
fn accepted(projects: &serde_json::Value, key: &str) -> bool {
    projects[key][ACCEPTED_FIELD].as_bool() == Some(true)
}

/// 配置模块错误的稳定类别；错误原文可能带出路径，不写进日志。
fn settings_error_type(error: &SettingsError) -> &'static str {
    match error {
        SettingsError::SourceDisabled { .. } => "source_disabled",
        SettingsError::LayerHashConflict { .. } => "hash_conflict",
        SettingsError::FieldOwnershipConflict { .. } => "ownership_conflict",
        SettingsError::CommitUnconfirmed { .. } => "commit_unconfirmed",
        SettingsError::LockTimeout { .. } => "lock_timeout",
        SettingsError::Validation(_) => "validation",
        SettingsError::UnknownWorkspace => "unknown_workspace",
        SettingsError::InvalidRequest(_) => "invalid_request",
        SettingsError::InvalidTarget(_) => "invalid_target",
        SettingsError::SourceSyntax(_) => "source_syntax",
        SettingsError::Unavailable(_) => "unavailable",
        SettingsError::Storage(_) => "storage",
        SettingsError::SourceBusy(_) => "source_busy",
        SettingsError::PostCommit { .. } => "post_commit",
        SettingsError::PartialGlobal { .. } => "partial_global",
    }
}
