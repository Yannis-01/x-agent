//! 会话选模随转录保存。旧主库映射只用于兼容迁移前的会话。

use context_management_contracts::session::{
    SessionError,
    service::{SessionMetaService, SessionService},
    session_meta::SetSessionMetaParams,
};
use cordis_plugin_sdk::{Service, ServiceRef};
use core_contracts::{ModelRef, SessionId};
use model_selection_contracts::{TranscriptModelFuture, TranscriptModelReader};
use serde_json::Value;
use std::sync::Arc;
use storage_contracts::storage::{DatabaseHandle, DbFilter, DbValue};
use tokio::sync::Mutex;

const TABLE: &str = "transcript_session_model_selections";
const CURRENT_MODEL: &str = "current_model";
const SELECTION_VERSION: u64 = 2;

pub use model_selection_contracts::TranscriptModelError;

/// 会话身份由会话服务核验，写入由 session-meta 提交到转录。
#[derive(Clone)]
pub struct TranscriptModelStore {
    database: DatabaseHandle,
    sessions: ServiceRef<SessionService>,
    metadata: ServiceRef<SessionMetaService>,
    writes: Arc<Mutex<()>>,
}

impl Service for TranscriptModelStore {
    const NAME: &'static str = "codeagent.model.transcript-model-store";
}

impl TranscriptModelReader for TranscriptModelStore {
    fn get<'a>(&'a self, session_id: &'a SessionId) -> TranscriptModelFuture<'a> {
        Box::pin(async move { self.session(session_id).await?.get().await })
    }
}

impl TranscriptModelStore {
    /// 保留主库连接以读取旧版本单独保存的模型选择。
    pub fn new(
        database: DatabaseHandle,
        sessions: ServiceRef<SessionService>,
        metadata: ServiceRef<SessionMetaService>,
    ) -> Self {
        Self {
            database,
            sessions,
            metadata,
            writes: Arc::new(Mutex::new(())),
        }
    }

    /// 会话查询已经读取了元数据，直接用本次响应的快照，避免重复加载整份会话。
    pub(crate) async fn for_response(&self, body: &Value) -> Option<ModelRef> {
        let session = TranscriptModelSession {
            store: self,
            id: SessionId::from(body.get("id")?.as_str()?.to_owned()),
            created_at_ms: body.pointer("/time/created")?.as_f64()? as i64,
        };
        let value = body
            .get("metadata")
            .and_then(|meta| meta.get(CURRENT_MODEL));
        session.resolve_saved(value.cloned()).await.ok().flatten()
    }

    /// 验证会话存在，并返回绑定到此次会话创建时间的模型映射。
    pub async fn session(
        &self,
        id: &SessionId,
    ) -> Result<TranscriptModelSession<'_>, TranscriptModelError> {
        let lookup = id.clone();
        let info = self
            .sessions
            .call_async(|service, _| async move { service.api.get_session(&lookup).await })
            .await
            .map_err(|_| TranscriptModelError::Unavailable)?
            .map_err(|error| match error {
                SessionError::NotFound | SessionError::InvalidInput(_) => {
                    TranscriptModelError::SessionNotFound
                }
                _ => TranscriptModelError::Unavailable,
            })?
            .info;
        // 会话删除后可重用 ID。创建时间可避免新会话继承旧会话的模型选择。
        let created_at_ms = i64::try_from(info.time.created.unwrap_or(0))
            .map_err(|_| TranscriptModelError::Unavailable)?;
        Ok(TranscriptModelSession {
            store: self,
            id: id.clone(),
            created_at_ms,
        })
    }
}

pub struct TranscriptModelSession<'a> {
    store: &'a TranscriptModelStore,
    id: SessionId,
    created_at_ms: i64,
}

impl TranscriptModelSession<'_> {
    pub async fn get(&self) -> Result<Option<ModelRef>, TranscriptModelError> {
        let lookup = self.id.clone();
        let value = self
            .store
            .metadata
            .call_async(|service, _| async move {
                service
                    .api
                    .get_session_meta(&lookup, crate::PLUGIN_ID, CURRENT_MODEL)
                    .await
            })
            .await
            .map_err(|_| TranscriptModelError::Unavailable)?
            .map_err(|_| TranscriptModelError::Unavailable)?;
        self.resolve_saved(value).await
    }

    // 最早的版本把裸 ModelRef 存在同一个键下，后来 SQLite 接管写入但没有清除旧值。
    // 只有带版本的元数据一定比主库新。只读查询不触发写入和 session/updated。
    async fn resolve_saved(
        &self,
        value: Option<Value>,
    ) -> Result<Option<ModelRef>, TranscriptModelError> {
        if let Some(mut current) = value {
            if let Some(fields) = current.as_object_mut()
                && fields.get("version").and_then(Value::as_u64) == Some(SELECTION_VERSION)
            {
                fields.remove("version");
                fields.remove("model_name");
            } else if let Some(model) = self.read_database().await? {
                return Ok(Some(model));
            }
            return serde_json::from_value(current)
                .map(Some)
                .map_err(|_| TranscriptModelError::Unavailable);
        }
        self.read_database().await
    }

    pub async fn set(
        &self,
        model: &ModelRef,
        model_name: Option<String>,
    ) -> Result<(), TranscriptModelError> {
        self.save(model, model_name, false).await
    }

    pub(crate) async fn initialize(
        &self,
        model: &ModelRef,
        model_name: Option<String>,
    ) -> Result<(), TranscriptModelError> {
        self.save(model, model_name, true).await
    }

    async fn save(
        &self,
        model: &ModelRef,
        model_name: Option<String>,
        initialize: bool,
    ) -> Result<(), TranscriptModelError> {
        let _serial = self.store.writes.lock().await;
        // 创建请求与异步 create 监听器可能同时到达，迟到的初始化不能覆盖 PUT。
        if initialize && self.get().await?.is_some() {
            return Ok(());
        }
        let mut value =
            serde_json::to_value(model).map_err(|_| TranscriptModelError::Unavailable)?;
        value["version"] = Value::from(SELECTION_VERSION);
        if let Some(name) = model_name {
            value["model_name"] = Value::String(name);
        }
        let params = SetSessionMetaParams {
            session_id: self.id.clone(),
            plugin_name: crate::PLUGIN_ID.to_owned(),
            name: CURRENT_MODEL.to_owned(),
            value: value.clone(),
            operation_id: None,
            expected_revision: None,
            expected_metadata_projection_revision: None,
        };
        let receipt = self
            .store
            .metadata
            .call_async(move |service, _| async move {
                if initialize {
                    service.api.set_session_meta(params).await
                } else {
                    // PUT 也可作用于重启后还没有打开的历史会话。
                    service.api.set_session_meta_detached(params).await
                }
            })
            .await
            .map_err(|_| TranscriptModelError::Unavailable)?
            .map_err(|_| TranscriptModelError::Unavailable)?;
        let key = (crate::PLUGIN_ID.to_owned(), CURRENT_MODEL.to_owned());
        if receipt.effective_snapshot.get(&key) != Some(&value) {
            return Err(TranscriptModelError::Unavailable);
        }
        Ok(())
    }

    fn key(&self) -> [(String, DbValue); 2] {
        [
            ("session_id".into(), DbValue::Text(self.id.as_str().into())),
            (
                "session_created_at_ms".into(),
                DbValue::Integer(self.created_at_ms),
            ),
        ]
    }

    async fn read_database(&self) -> Result<Option<ModelRef>, TranscriptModelError> {
        let filter = DbFilter {
            eq: self.key().into(),
            limit: Some(1),
            ..DbFilter::default()
        };
        let Some(mut row) = self
            .store
            .database
            .db_query(TABLE.into(), filter)
            .await
            .map_err(|_| TranscriptModelError::Unavailable)?
            .pop()
        else {
            return Ok(None);
        };
        let Some(DbValue::Text(model_id)) = row.remove("model_id") else {
            return Err(TranscriptModelError::Unavailable);
        };
        let provider_id = match row.remove("provider_id") {
            Some(DbValue::Text(provider_id)) => Some(provider_id),
            // 省略接入标识是合法的选模结果；列类型不对才是数据损坏。
            None | Some(DbValue::Null) => None,
            Some(_) => return Err(TranscriptModelError::Unavailable),
        };
        Ok(Some(ModelRef {
            provider_id,
            model_id,
        }))
    }
}
