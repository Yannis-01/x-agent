//! Model selections for transcript-backed sessions, stored in the main SQLite database.

use context_management_contracts::session::{
    SessionError,
    service::{SessionMetaService, SessionService},
};
use cordis_plugin_sdk::{Service, ServiceRef};
use core_contracts::{ModelRef, SessionId};
use model_selection_contracts::{TranscriptModelFuture, TranscriptModelReader};
use storage_contracts::storage::{DatabaseHandle, DbFilter, DbRecord, DbValue, StorageError};

const TABLE: &str = "transcript_session_model_selections";

pub use model_selection_contracts::TranscriptModelError;

/// 主库里的模型映射。会话身份由已有的会话服务核验。
#[derive(Clone)]
pub struct TranscriptModelStore {
    database: DatabaseHandle,
    sessions: ServiceRef<SessionService>,
    legacy_metadata: ServiceRef<SessionMetaService>,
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
    /// 使用主库连接、会话查询和旧会话元数据服务构建模型映射存储。
    pub fn new(
        database: DatabaseHandle,
        sessions: ServiceRef<SessionService>,
        legacy_metadata: ServiceRef<SessionMetaService>,
    ) -> Self {
        Self {
            database,
            sessions,
            legacy_metadata,
        }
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
        if let Some(model) = self.read_database().await? {
            return Ok(Some(model));
        }
        let lookup = self.id.clone();
        let legacy = self
            .store
            .legacy_metadata
            .call_async(|service, _| async move {
                service
                    .api
                    .get_session_meta(&lookup, "model_selection", "current_model")
                    .await
            })
            .await
            .map_err(|_| TranscriptModelError::Unavailable)?
            .map_err(|_| TranscriptModelError::Unavailable)?;
        let Some(legacy) = legacy else {
            return Ok(None);
        };
        let model =
            serde_json::from_value(legacy).map_err(|_| TranscriptModelError::Unavailable)?;
        // 只在主库尚无记录时导入旧值，保留并发 PUT 已写入的新选择。
        match self
            .store
            .database
            .db_insert(TABLE.into(), self.record(&model))
            .await
        {
            Ok(()) => Ok(Some(model)),
            Err(StorageError::Conflict(_)) => self.read_database().await,
            Err(_) => Err(TranscriptModelError::Unavailable),
        }
    }

    pub async fn set(
        &self,
        model: &ModelRef,
        model_name: Option<String>,
    ) -> Result<(), TranscriptModelError> {
        let mut row = self.record(model);
        row.insert(
            "model_name".into(),
            model_name.map_or(DbValue::Null, DbValue::Text),
        );
        self.store
            .database
            .db_upsert(TABLE.into(), row)
            .await
            .map(|_| ())
            .map_err(|_| TranscriptModelError::Unavailable)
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

    fn record(&self, model: &ModelRef) -> DbRecord {
        let mut row = DbRecord::from(self.key());
        row.insert(
            "provider_id".into(),
            model
                .provider_id
                .as_ref()
                .map(|provider_id| DbValue::Text(provider_id.clone()))
                .unwrap_or(DbValue::Null),
        );
        row.insert("model_id".into(), DbValue::Text(model.model_id.clone()));
        row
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
