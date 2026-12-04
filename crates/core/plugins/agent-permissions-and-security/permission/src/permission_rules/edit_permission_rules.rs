//! 二期：规则的查询、新增和删除，入参出参与 SDK HTTP 接口 permission.rules.* 一致。
//! 增删都写入配置文件，再按规则来源刷新内存里的规则。
use super::SyncConfiguredPermissionRules;
use crate::contracts::permission::{PermissionError, PermissionFuture};
use crate::contracts::permission_rules::{
    AddPermissionRuleReceipt, AddPermissionRuleRequest, DeletePermissionRuleRequest,
    EditPermissionRules, ListPermissionRulesQuery, PermissionRuleItem,
};
use crate::permission_evaluate::write_permission_settings::SettingsPermissionRuleWriter;
use std::path::PathBuf;
use std::sync::Arc;

/// 规则查询、新增和删除的实现。
pub struct EditConfiguredPermissionRules {
    writer: Arc<SettingsPermissionRuleWriter>,
    sync: Arc<SyncConfiguredPermissionRules>,
    default_working_directory: Option<PathBuf>,
}

impl EditConfiguredPermissionRules {
    /// 创建规则增删查入口。
    pub fn new(
        writer: Arc<SettingsPermissionRuleWriter>,
        sync: Arc<SyncConfiguredPermissionRules>,
        default_working_directory: Option<PathBuf>,
    ) -> Self {
        Self {
            writer,
            sync,
            default_working_directory,
        }
    }

    /// 目标工作目录：优先使用 directory；directory 和 workspace 都没有传时使用默认工作目录。
    ///
    /// 只传 workspace 时返回错误：目前没有按工作空间 ID 反查目录的方法，
    /// 与其悄悄退回到别的目录，不如明确拒绝。
    // TODO(默认工作目录)：规格要求 directory 为空时取当前会话的工作目录，接口里目前没有会话信息。
    fn directory(
        &self,
        directory: Option<String>,
        workspace: Option<String>,
    ) -> Result<Option<PathBuf>, PermissionError> {
        let directory = directory.filter(|directory| !directory.trim().is_empty());
        if directory.is_none() && workspace.is_some() {
            return Err(PermissionError::InvalidRequest(
                "resolving a rule request by workspace is not supported; pass directory".into(),
            ));
        }
        Ok(directory
            .map(PathBuf::from)
            .or_else(|| self.default_working_directory.clone()))
    }

    /// 写入配置后由配置变更通知负责刷新；这里再刷新一次，保证调用返回时规则已经生效。
    async fn reload(
        &self,
        source: crate::contracts::permission_rules::PermissionRuleSource,
        directory: Option<PathBuf>,
    ) {
        let _ = self
            .sync
            .reload_rule_source(source, directory.as_deref())
            .await;
    }
}

impl EditPermissionRules for EditConfiguredPermissionRules {
    fn add_permission_rule(
        &self,
        request: AddPermissionRuleRequest,
    ) -> PermissionFuture<'_, AddPermissionRuleReceipt> {
        Box::pin(async move {
            let directory = self.directory(request.directory.clone(), request.workspace.clone())?;
            let source = request.source;
            let rule = self
                .writer
                .add_permission_rule(request, directory.as_deref())
                .await?;
            self.reload(source, directory).await;
            Ok(AddPermissionRuleReceipt {
                success: true,
                rule,
            })
        })
    }
    fn delete_permission_rule(
        &self,
        request: DeletePermissionRuleRequest,
    ) -> PermissionFuture<'_, bool> {
        Box::pin(async move {
            let directory = self.directory(request.directory.clone(), request.workspace.clone())?;
            let source = request.source;
            let deleted = self
                .writer
                .delete_permission_rule(request, directory.as_deref())
                .await?;
            self.reload(source, directory).await;
            Ok(deleted)
        })
    }
    fn list_permission_rules(
        &self,
        query: ListPermissionRulesQuery,
    ) -> PermissionFuture<'_, Vec<PermissionRuleItem>> {
        Box::pin(async move {
            let directory = self.directory(query.directory, query.workspace)?;
            self.writer
                .list_permission_rules(directory.as_deref(), query.behavior)
                .await
        })
    }
}
