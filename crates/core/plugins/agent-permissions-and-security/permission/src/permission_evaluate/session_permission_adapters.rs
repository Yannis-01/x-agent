//! 通过会话模块保存会话的权限模式，以及查询会话的工作目录。
//! 权限模式保存在会话元数据里，键是 (写入方 codeagent.permission, 字段名 permission_mode)。
use crate::contracts::permission::{PermissionError, PermissionFuture};
use crate::permission_evaluate::config::{ReadSessionDirectory, StoreSessionPermissionMode};
use context_management_contracts::SessionId;
use context_management_contracts::session::service::SessionMetaService;
use context_management_contracts::session::service::session::SessionService;
use context_management_contracts::session::session_meta::SetSessionMetaParams;
use cordis_plugin_sdk::Context;
use serde_json::Value;
use std::path::PathBuf;

/// 权限模式在会话元数据里的写入方名称。
pub const PERMISSION_MODE_META_PLUGIN: &str = "codeagent.permission";
/// 权限模式在会话元数据里的字段名。
pub const PERMISSION_MODE_META_NAME: &str = permission_contracts::PERMISSION_MODE_META_NAME;

fn unavailable() -> PermissionError {
    PermissionError::StoreFailure("session service is unavailable".into())
}

/// 用会话模块的元数据接口保存会话的权限模式。
pub struct SessionMetaPermissionModeStore {
    context: Context,
}

impl SessionMetaPermissionModeStore {
    /// 使用插件所在的上下文创建；每次读写时再查找会话服务。
    pub fn new(context: Context) -> Self {
        Self { context }
    }
}

impl StoreSessionPermissionMode for SessionMetaPermissionModeStore {
    fn load_permission_mode(&self, session_id: &str) -> PermissionFuture<'_, Option<String>> {
        // 先复制出会话 ID，异步块不借用入参。
        let session_id = session_id.to_owned();
        Box::pin(async move {
            let service = self
                .context
                .get::<SessionMetaService>()
                .map_err(|_| unavailable())?;
            let value = service
                .call_async(|s, _| {
                    let session_id = SessionId::from(session_id);
                    async move {
                        s.api
                            .get_session_meta(
                                &session_id,
                                PERMISSION_MODE_META_PLUGIN,
                                PERMISSION_MODE_META_NAME,
                            )
                            .await
                    }
                })
                .await
                .map_err(|_| unavailable())?
                .map_err(|error| PermissionError::StoreFailure(format!("{error:?}")))?;
            Ok(value.and_then(|value| value.as_str().map(str::to_owned)))
        })
    }

    fn save_permission_mode(&self, session_id: &str, mode: &str) -> PermissionFuture<'_, ()> {
        // 先复制出入参，异步块不借用它们。
        let (session_id, mode) = (session_id.to_owned(), mode.to_owned());
        Box::pin(async move {
            let service = self
                .context
                .get::<SessionMetaService>()
                .map_err(|_| unavailable())?;
            service
                .call_async(|s, _| {
                    let params = SetSessionMetaParams {
                        session_id: SessionId::from(session_id),
                        plugin_name: PERMISSION_MODE_META_PLUGIN.to_owned(),
                        name: PERMISSION_MODE_META_NAME.to_owned(),
                        value: Value::String(mode),
                        operation_id: None,
                        expected_revision: None,
                        expected_metadata_projection_revision: None,
                    };
                    async move { s.api.set_session_meta(params).await }
                })
                .await
                .map_err(|_| unavailable())?
                .map_err(|error| PermissionError::StoreFailure(format!("{error:?}")))?;
            Ok(())
        })
    }
}

/// 用会话模块的会话接口查询会话的工作目录。
pub struct SessionServiceDirectoryReader {
    context: Context,
}

impl SessionServiceDirectoryReader {
    /// 使用插件所在的上下文创建；每次查询时再查找会话服务。
    pub fn new(context: Context) -> Self {
        Self { context }
    }
}

impl ReadSessionDirectory for SessionServiceDirectoryReader {
    fn read_session_directory(&self, session_id: &str) -> PermissionFuture<'_, Option<PathBuf>> {
        // 先复制出会话 ID，异步块不借用入参。
        let session_id = session_id.to_owned();
        Box::pin(async move {
            let directory = async {
                let service = self.context.get::<SessionService>().ok()?;
                service
                    .call_async(|s, _| {
                        let session_id = SessionId::from(session_id);
                        async move { s.api.get_cwd(&session_id) }
                    })
                    .await
                    .ok()?
                    .ok()
            }
            .await;
            Ok(directory)
        })
    }
}
