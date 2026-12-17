//! 二期：规则的查询、新增和删除，入参出参与 SDK HTTP 接口 permission.rules.* 一致。
//! 配置来源的增删都写入配置文件，再按规则来源刷新内存里的规则；
//! 会话来源的规则只保存在内存里，只对传入的会话生效。
use super::SyncConfiguredPermissionRules;
use super::session_permission_rules::EditSessionPermissionRules;
use crate::contracts::permission::{PermissionError, PermissionFuture};
use crate::contracts::permission_rules::{
    AddPermissionRuleReceipt, AddPermissionRuleRequest, DeletePermissionRuleRequest,
    EditPermissionRules, ListPermissionRulesQuery, PermissionRuleItem, PermissionRuleSource,
    RulesOfSource,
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
    fn replace_permission_rules(
        &self,
        rules: RulesOfSource,
        directory: Option<String>,
    ) -> PermissionFuture<'_, bool> {
        Box::pin(async move {
            let directory = self.directory(directory, None)?;
            let source = rules.source;
            let changed = self
                .writer
                .replace_permission_rules(directory.as_deref(), &rules)
                .await?;
            self.reload(source, directory).await;
            Ok(changed)
        })
    }
}

/// 规则查询、新增和删除的入口：配置来源的规则写入配置文件，会话来源的规则只保存在内存里。
pub struct EditAllPermissionRules {
    configured: Arc<EditConfiguredPermissionRules>,
    sessions: Arc<EditSessionPermissionRules>,
}

impl EditAllPermissionRules {
    /// 创建规则增删查入口。
    pub fn new(
        configured: Arc<EditConfiguredPermissionRules>,
        sessions: Arc<EditSessionPermissionRules>,
    ) -> Self {
        Self {
            configured,
            sessions,
        }
    }

    /// 检查新增和删除请求里的会话 ID：会话来源必须提供，其他来源不能提供。
    fn session_id(
        source: PermissionRuleSource,
        session_id: &Option<String>,
    ) -> Result<Option<String>, PermissionError> {
        let session_id = trim_session_id(session_id.as_deref())?;
        match (source, session_id.clone()) {
            (PermissionRuleSource::Session, Some(_)) => Ok(session_id),
            (PermissionRuleSource::Session, None) => Err(PermissionError::InvalidRequest(
                "source session requires sessionId".into(),
            )),
            (_, Some(_)) => Err(PermissionError::InvalidRequest(
                "sessionId is only valid for source session".into(),
            )),
            (_, None) => Ok(None),
        }
    }
}

/// 去掉会话 ID 两端的空白；传了空白值时返回错误，没有传时返回 None。
fn trim_session_id(session_id: Option<&str>) -> Result<Option<String>, PermissionError> {
    match session_id.map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) => Ok(Some(id.to_owned())),
        None if session_id.is_some() => Err(PermissionError::InvalidRequest(
            "sessionId must not be empty".into(),
        )),
        None => Ok(None),
    }
}

impl EditPermissionRules for EditAllPermissionRules {
    fn add_permission_rule(
        &self,
        request: AddPermissionRuleRequest,
    ) -> PermissionFuture<'_, AddPermissionRuleReceipt> {
        Box::pin(async move {
            match Self::session_id(request.source, &request.session_id)? {
                Some(session_id) => {
                    let rule = self
                        .sessions
                        .add_permission_rule(&session_id, request.behavior, request.rule_value)
                        .await?;
                    Ok(AddPermissionRuleReceipt {
                        success: true,
                        rule,
                    })
                }
                None => self.configured.add_permission_rule(request).await,
            }
        })
    }
    fn delete_permission_rule(
        &self,
        request: DeletePermissionRuleRequest,
    ) -> PermissionFuture<'_, bool> {
        Box::pin(async move {
            match Self::session_id(request.source, &request.session_id)? {
                Some(session_id) => {
                    self.sessions
                        .delete_permission_rule(
                            &session_id,
                            request.behavior,
                            &request.raw_rule_string,
                        )
                        .await
                }
                None => self.configured.delete_permission_rule(request).await,
            }
        })
    }
    fn list_permission_rules(
        &self,
        query: ListPermissionRulesQuery,
    ) -> PermissionFuture<'_, Vec<PermissionRuleItem>> {
        Box::pin(async move {
            let session_id = trim_session_id(query.session_id.as_deref())?;
            let behavior = query.behavior;
            // 先返回各配置来源的规则，再附上该会话的内存规则。
            let mut items = self.configured.list_permission_rules(query).await?;
            if let Some(session_id) = session_id {
                items.extend(
                    self.sessions
                        .list_permission_rules(&session_id, behavior)
                        .await?,
                );
            }
            Ok(items)
        })
    }
    fn replace_permission_rules(
        &self,
        rules: RulesOfSource,
        directory: Option<String>,
    ) -> PermissionFuture<'_, bool> {
        Box::pin(async move {
            match rules.source {
                PermissionRuleSource::Session => {
                    let Some(session_id) = directory else {
                        return Err(PermissionError::InvalidRequest(
                            "source session requires sessionId in directory".into(),
                        ));
                    };
                    self.sessions
                        .replace_permission_rules(&session_id, &rules)
                        .await
                }
                _ => {
                    self.configured
                        .replace_permission_rules(rules, directory)
                        .await
                }
            }
        })
    }
}
