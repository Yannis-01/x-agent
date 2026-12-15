//! 会话选模只使用现有的 session-meta 读写，个人偏好由独立的默认模型接口管理。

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

impl TranscriptModelReader for TranscriptModelStore {
    fn get<'a>(&'a self, session_id: &'a SessionId) -> TranscriptModelFuture<'a> {
        Box::pin(async move { self.session(session_id).await?.get().await })
    }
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

    /// 已打开的会话只需查登记信息。重启后未打开的会话由会话服务核验转录。
    pub async fn session(
        &self,
        id: &SessionId,
    ) -> Result<TranscriptModelSession<'_>, TranscriptModelError> {
        let lookup = id.clone();
        let registered = self
            .sessions
            .call(|service, _| service.api.get_workspace_id(id))
            .map_err(|_| TranscriptModelError::Unavailable)?;
        match registered {
            Ok(_) => {}
            Err(SessionError::NotFound) => {
                self.sessions
                    .call_async(|service, _| async move { service.api.get_session(&lookup).await })
                    .await
                    .map_err(|_| TranscriptModelError::Unavailable)?
                    .map_err(session_error)?;
            }
            Err(error) => return Err(session_error(error)),
        }
        Ok(TranscriptModelSession {
            store: self,
            id: id.clone(),
        })
    }
}

fn session_error(error: SessionError) -> TranscriptModelError {
    match error {
        SessionError::NotFound | SessionError::InvalidInput(_) => {
            TranscriptModelError::SessionNotFound
        }
        _ => TranscriptModelError::Unavailable,
    }
}

pub(crate) fn decode_model(mut value: Value) -> Result<ModelRef, TranscriptModelError> {
    if let Some(fields) = value.as_object_mut() {
        if let Some(version) = fields.remove("version")
            && version.as_u64() != Some(SELECTION_VERSION)
        {
            return Err(TranscriptModelError::Unavailable);
        }
        fields.remove("model_name");
    }
    serde_json::from_value(value).map_err(|_| TranscriptModelError::Unavailable)
}

pub struct TranscriptModelSession<'a> {
    store: &'a TranscriptModelStore,
    id: SessionId,
}

impl TranscriptModelSession<'_> {
    pub async fn get(&self) -> Result<Option<ModelRef>, TranscriptModelError> {
        self.value().await?.map(decode_model).transpose()
    }

    pub(crate) async fn value(&self) -> Result<Option<Value>, TranscriptModelError> {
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
        Ok(value)
    }

    pub async fn set(
        &self,
        model: &ModelRef,
        name: Option<String>,
    ) -> Result<(), TranscriptModelError> {
        let _serial = self.store.writes.lock().await;
        self.commit(model, name, false).await
    }

    /// 缺省值和创建事件都不能覆盖已经提交的切模，以锁内读到的实际值为准。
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
