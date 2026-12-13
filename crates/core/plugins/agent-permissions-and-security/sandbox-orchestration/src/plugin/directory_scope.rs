//! 取得会话目录范围的适配：调用权限插件发布的查询服务。
use crate::orchestrator::DirectoryScopeSource;
use std::{future::Future, pin::Pin};
use permission_contracts::directory_scope::{
    DirectoryScopeError, QuerySessionDirectoryScope, SessionDirectoryScope,
    SessionDirectoryScopeService,
};

/// 通过 Cordis 服务引用调用权限插件。
pub struct CordisDirectoryScope(SessionDirectoryScopeService);

impl CordisDirectoryScope {
    /// 包装权限插件发布的服务。
    pub fn new(service: SessionDirectoryScopeService) -> Self {
        Self(service)
    }
}

impl DirectoryScopeSource for CordisDirectoryScope {
    fn scope<'a>(
        &'a self,
        session_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<SessionDirectoryScope, DirectoryScopeError>> + Send + 'a>>
    {
        QuerySessionDirectoryScope::session_directory_scope(&self.0, session_id)
    }
}