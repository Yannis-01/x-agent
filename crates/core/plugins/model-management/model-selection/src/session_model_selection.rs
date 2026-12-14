//! 会话选模随转录保存。同步入口只读活跃投影，异步入口可回放并补齐历史会话。

use context_management_contracts::session::{
    SessionError,
    service::{SessionMetaService, SessionService},
    session_meta::SetSessionMetaParams,
};
use cordis_plugin_sdk::{Service, ServiceRef};
use core_contracts::{ModelRef, SessionId};
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::Mutex;

pub(crate) const CURRENT_MODEL: &str = "current_model";
const SELECTION_VERSION: u64 = 2;

pub use model_selection_contracts::TranscriptModelError;

/// 会话身份由会话服务核验，写入由 session-meta 提交到转录。
#[derive(Clone)]
pub struct TranscriptModelStore {
    sessions: ServiceRef<SessionService>,
    metadata: ServiceRef<SessionMetaService>,
    writes: Arc<Mutex<()>>,
}

impl Service for TranscriptModelStore {
    const NAME: &'static str = "codeagent.model.transcript-model-store";
}

impl TranscriptModelStore {
    pub fn new(
        sessions: ServiceRef<SessionService>,
        metadata: ServiceRef<SessionMetaService>,
    ) -> Self {
        Self {
            sessions,
            metadata,
            writes: Arc::new(Mutex::new(())),
        }
    }

    /// Only a live projection can satisfy the synchronous model-selection contract.
    pub(crate) fn cached(
        &self,
        id: &SessionId,
    ) -> Result<Option<Option<ModelRef>>, TranscriptModelError> {
        self.metadata
            .call(|meta, _| {
                meta.api
                    .cached_session_meta(id, crate::PLUGIN_ID, CURRENT_MODEL)
            })
            .map_err(|_| TranscriptModelError::Unavailable)?
            .map(|value| value.map(decode_model).transpose())
            .transpose()
    }

    pub(crate) async fn warm(&self, id: &SessionId) -> Result<(), TranscriptModelError> {
        self.value(id).await.map(drop)
    }

    /// Import only the matching incarnation. A v2 value wins even after an interrupted import.
    pub async fn import(
        &self,
        id: &SessionId,
        created: i64,
        json: &str,
    ) -> Result<(), TranscriptModelError> {
        let session = self.session(id).await?;
        if session.created_at_ms != created {
            return Err(TranscriptModelError::SessionNotFound);
        }
        let _guard = self.writes.lock().await;
        if self.value(id).await?.as_ref().is_some_and(versioned) {
            return Ok(());
        }
        let value: Value =
            serde_json::from_str(json).map_err(|_| TranscriptModelError::Unavailable)?;
        let name = value
            .get("model_name")
            .and_then(Value::as_str)
            .map(str::to_owned);
        session.commit(&decode_model(value)?, name, false).await
    }

    pub(crate) async fn value(
        &self,
        id: &SessionId,
    ) -> Result<Option<Value>, TranscriptModelError> {
        let id = id.clone();
        self.metadata
            .call_async(move |service, _| async move {
                service
                    .api
                    .get_session_meta(&id, crate::PLUGIN_ID, CURRENT_MODEL)
                    .await
            })
            .await
            .map_err(|_| TranscriptModelError::Unavailable)?
            .map_err(|_| TranscriptModelError::Unavailable)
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
        self.store
            .value(&self.id)
            .await?
            .map(decode_model)
            .transpose()
    }

    /// Re-read under the same lock as PUT. Return the winner, never a stale default.
    pub(crate) async fn fill(
        &self,
        model: ModelRef,
        name: Option<String>,
        active_only: bool,
    ) -> Result<ModelRef, TranscriptModelError> {
        let _serial = self.store.writes.lock().await;
        if let Some(saved) = self.get().await? {
            return Ok(saved);
        }
        self.commit(&model, name, active_only).await?;
        Ok(model)
    }

    pub async fn set(
        &self,
        model: &ModelRef,
        model_name: Option<String>,
    ) -> Result<(), TranscriptModelError> {
        let _serial = self.store.writes.lock().await;
        self.commit(model, model_name, false).await
    }

    async fn commit(
        &self,
        model: &ModelRef,
        model_name: Option<String>,
        active_only: bool,
    ) -> Result<(), TranscriptModelError> {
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
                if active_only {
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
}

fn versioned(value: &Value) -> bool {
    value.get("version").and_then(Value::as_u64) == Some(SELECTION_VERSION)
}

pub(crate) fn decode_model(mut value: Value) -> Result<ModelRef, TranscriptModelError> {
    if versioned(&value)
        && let Some(fields) = value.as_object_mut()
    {
        fields.remove("version");
        fields.remove("model_name");
    }
    serde_json::from_value(value).map_err(|_| TranscriptModelError::Unavailable)
}
