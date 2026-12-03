//! 二期：规则的查询、新增和删除，入参出参与 SDK HTTP 接口 permission.rules.* 一致。
//! 增删都写入配置文件，再按规则来源刷新内存里的规则。
use super::SyncConfiguredPermissionRules;
use crate::permission_evaluate::write_permission_settings::SettingsPermissionRuleWriter;
use permission_approval_contracts::permission::PermissionFuture;
use permission_approval_contracts::permission_rules::{
    AddPermissionRuleReceipt, AddPermissionRuleRequest, DeletePermissionRuleRequest,
    EditPermissionRules, ListPermissionRulesQuery, PermissionRuleItem,
};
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

    /// 目标工作目录：优先使用 directory；没有时使用默认工作目录。
    // TODO(默认工作目录)：规格要求 directory 为空时取当前会话的工作目录，或用 workspace 反查，
    // 这两种方式都还没有来源，目前退回默认工作目录。
    fn directory(&self, directory: Option<String>) -> Option<PathBuf> {
        directory
            .filter(|directory| !directory.trim().is_empty())
            .map(PathBuf::from)
            .or_else(|| self.default_working_directory.clone())
    }

    /// 写入配置后由配置变更通知负责刷新；这里再刷新一次，保证调用返回时规则已经生效。
    async fn reload(
        &self,
        source: permission_approval_contracts::permission_rules::PermissionRuleSource,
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
            let directory = self.directory(request.directory.clone());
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
            let directory = self.directory(request.directory.clone());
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
            let directory = self.directory(query.directory);
            self.writer
                .list_permission_rules(directory.as_deref(), query.behavior)
                .await
        })
    }
}
