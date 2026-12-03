//! 二期：规则增删查接口。增删都写入配置文件，再把该工作目录的规则重新加载到内存。
use super::{
    load_permission_rules::sync_configured_permission_rules,
    manage_permission_rules::ManagePermissionRules,
};
use crate::permission_evaluate::write_permission_settings::SettingsPermissionRuleWriter;
use permission_approval_contracts::permission::PermissionFuture;
use permission_approval_contracts::permission_rules::{
    EditPermissionRuleRequest, EditPermissionRules, PermissionRulesOfSource,
};
use std::path::PathBuf;
use std::sync::Arc;

/// 规则增删查的实现：写入配置后，用最新的配置刷新内存里的规则。
pub struct EditConfiguredPermissionRules {
    writer: Arc<SettingsPermissionRuleWriter>,
    rules: Arc<ManagePermissionRules>,
    read_settings: Arc<dyn crate::permission_evaluate::config::ReadPermissionSettings>,
    default_working_directory: Option<PathBuf>,
}

impl EditConfiguredPermissionRules {
    /// 创建规则增删查入口。
    pub fn new(
        writer: Arc<SettingsPermissionRuleWriter>,
        rules: Arc<ManagePermissionRules>,
        read_settings: Arc<dyn crate::permission_evaluate::config::ReadPermissionSettings>,
        default_working_directory: Option<PathBuf>,
    ) -> Self {
        Self {
            writer,
            rules,
            read_settings,
            default_working_directory,
        }
    }

    fn directory(&self, directory: Option<String>) -> Option<PathBuf> {
        directory
            .map(PathBuf::from)
            .or_else(|| self.default_working_directory.clone())
    }

    /// 写入配置后刷新该工作目录的规则。刷新失败时规则仍在配置里，下次配置变更会再加载。
    async fn reload(
        &self,
        directory: Option<PathBuf>,
    ) -> Result<(), permission_approval_contracts::permission::PermissionError> {
        let settings = self
            .read_settings
            .read_permission_settings(directory.as_deref())
            .await;
        if let Ok(settings) = settings {
            sync_configured_permission_rules(&self.rules, &settings, directory.as_deref()).await?;
        }
        Ok(())
    }
}

impl EditPermissionRules for EditConfiguredPermissionRules {
    fn add_permission_rule(&self, request: EditPermissionRuleRequest) -> PermissionFuture<'_, ()> {
        Box::pin(async move {
            let directory = self.directory(request.directory.clone());
            self.writer.add_permission_rule(request).await?;
            self.reload(directory).await
        })
    }
    fn delete_permission_rule(
        &self,
        request: EditPermissionRuleRequest,
    ) -> PermissionFuture<'_, ()> {
        Box::pin(async move {
            let directory = self.directory(request.directory.clone());
            self.writer.delete_permission_rule(request).await?;
            self.reload(directory).await
        })
    }
    fn load_permission_rules(
        &self,
        directory: Option<String>,
    ) -> PermissionFuture<'_, Vec<PermissionRulesOfSource>> {
        Box::pin(async move {
            let directory = self.directory(directory);
            self.writer
                .load_permission_rules(directory.as_deref())
                .await
        })
    }
}
