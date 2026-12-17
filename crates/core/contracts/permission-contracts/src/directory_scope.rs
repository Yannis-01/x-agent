//! 按会话查询沙箱可以使用的目录范围。
//!
//! 权限插件持有会话的工作目录、额外目录和权限规则，因此由它回答。沙箱业务插件
//! 只依赖本模块，不依赖权限插件的实现。

use crate::BoxFuture;
use cordis_plugin_sdk::Service;
use std::{path::PathBuf, sync::Arc};

/// 一个会话在沙箱里的目录范围。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionDirectoryScope {
    /// 会话的当前工作目录。
    pub working_directory: PathBuf,
    /// 可以读写的目录：工作目录、额外目录，以及允许 Write 或 Edit 的规则写明的目录。
    pub read_write_roots: Vec<PathBuf>,
    /// 只读的目录：允许 Read 的规则写明的目录。
    pub read_only_roots: Vec<PathBuf>,
}

/// 查询失败的原因。
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DirectoryScopeError {
    /// 没有这个会话，或者会话还没有工作目录。
    #[error("the session has no working directory yet")]
    SessionNotFound,
    /// 会话状态目前读不出来；载荷是供调用方记录的原因。
    #[error("the session directory scope is unavailable: {0}")]
    Unavailable(String),
}

/// 按会话查询目录范围的端口。
pub trait QuerySessionDirectoryScope: Send + Sync {
    /// 返回会话的当前目录范围。
    fn session_directory_scope<'a>(
        &'a self,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<SessionDirectoryScope, DirectoryScopeError>>;
}

/// 权限插件发布的目录范围查询服务槽。
#[derive(Clone)]
pub struct SessionDirectoryScopeService(Arc<dyn QuerySessionDirectoryScope>);

impl SessionDirectoryScopeService {
    /// 用端口实现构造服务。
    pub fn new(backend: Arc<dyn QuerySessionDirectoryScope>) -> Self {
        Self(backend)
    }
}

impl Service for SessionDirectoryScopeService {
    const NAME: &'static str = "codeagent.permission.directory_scope";
}

impl QuerySessionDirectoryScope for SessionDirectoryScopeService {
    fn session_directory_scope<'a>(
        &'a self,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<SessionDirectoryScope, DirectoryScopeError>> {
        self.0.session_directory_scope(session_id)
    }
}
