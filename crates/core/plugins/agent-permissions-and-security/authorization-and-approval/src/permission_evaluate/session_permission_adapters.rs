//! 通过会话模块保存会话的权限模式，以及查询会话的工作目录。
//! 权限模式保存在会话元数据里：写入时向会话转录追加一条元数据变更记录，读取时取会话信息里的元数据。
use crate::permission_evaluate::config::{ReadSessionDirectory, StoreSessionPermissionMode};
use context_management_contracts::SessionId;
use context_management_contracts::session::service::session::SessionService;
use context_management_contracts::transcript::service::transcript::TranscriptService;
use context_management_contracts::transcript::transcript::{
    EntryBase, EntryInput, MetadataChangedEntry, MetadataEventSource,
};
use cordis_plugin_sdk::Context;
use permission_approval_contracts::permission::{PermissionError, PermissionFuture};
use serde_json::Value;
use std::path::PathBuf;

/// 权限模式在会话元数据里的写入方名称。
pub const PERMISSION_MODE_META_PLUGIN: &str = "codeagent.permission";
/// 权限模式在会话元数据里的字段名。
pub const PERMISSION_MODE_META_NAME: &str = "permission_mode";

fn unavailable() -> PermissionError {
    PermissionError::StoreFailure("session service is unavailable".into())
}

/// 用会话模块的元数据能力保存会话的权限模式。
pub struct SessionMetaPermissionModeStore {
    context: Context,
}

impl SessionMetaPermissionModeStore {
    /// 使用插件所在的上下文创建；每次读写时再查找会话服务。
    pub fn new(context: Context) -> Self {
        Self { context }
    }
}

/// 从会话元数据里取出权限模式。键的写法以会话模块的约定为准。
// TODO(元数据键的写法)：会话模块把 (写入方, 字段名) 投影到会话信息时使用的键名待确认，
// 这里同时兼容 "写入方.字段名" 和按写入方分组两种写法。
fn permission_mode_of(metadata: &serde_json::Map<String, Value>) -> Option<String> {
    let value = metadata
        .get(&format!(
            "{PERMISSION_MODE_META_PLUGIN}.{PERMISSION_MODE_META_NAME}"
        ))
        .or_else(|| {
            metadata
                .get(PERMISSION_MODE_META_PLUGIN)
                .and_then(|group| group.get(PERMISSION_MODE_META_NAME))
        })?;
    value.as_str().map(str::to_owned)
}

impl StoreSessionPermissionMode for SessionMetaPermissionModeStore {
    fn load_permission_mode(&self, session_id: &str) -> PermissionFuture<'_, Option<String>> {
        // 先复制出会话 ID，异步块不借用入参。
        let session_id = session_id.to_owned();
        Box::pin(async move {
            let service = self
                .context
                .get::<SessionService>()
                .map_err(|_| unavailable())?;
            let response = service
                .call_async(|s, _| {
                    let session_id = SessionId::from(session_id);
                    async move { s.api.get_session(&session_id).await }
                })
                .await
                .map_err(|_| unavailable())?
                .map_err(|error| PermissionError::StoreFailure(format!("{error:?}")))?;
            Ok(permission_mode_of(&response.metadata))
        })
    }

    fn save_permission_mode(&self, session_id: &str, mode: &str) -> PermissionFuture<'_, ()> {
        // 先复制出入参，异步块不借用它们。
        let (session_id, mode) = (session_id.to_owned(), mode.to_owned());
        Box::pin(async move {
            let service = self
                .context
                .get::<TranscriptService>()
                .map_err(|_| unavailable())?;
            service
                .call_async(move |s, _| {
                    let entry = MetadataChangedEntry {
                        base: EntryBase {
                            session_id: session_id.clone(),
                        },
                        plugin_name: PERMISSION_MODE_META_PLUGIN.to_owned(),
                        name: PERMISSION_MODE_META_NAME.to_owned(),
                        value: Some(Value::String(mode)),
                        deleted: false,
                        source: MetadataEventSource::Set,
                        // 辅助序号只用于诊断，不做并发检查时可以从 1 开始。
                        metadata_projection_revision: 1,
                        expected_metadata_projection_revision: None,
                    };
                    async move {
                        s.api
                            .append_entry(
                                &SessionId::from(session_id),
                                EntryInput::MetadataChanged(entry),
                                None,
                                None,
                            )
                            .await
                    }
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
