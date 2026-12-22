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
use std::{collections::HashMap, sync::Arc};
use tokio::sync::Mutex;

pub(crate) const CURRENT_MODEL: &str = "current_model";
const SELECTION_VERSION: u64 = 2;

pub use model_selection_contracts::TranscriptModelError;

type PendingCheck = dyn Fn(&SessionId) -> Result<bool, TranscriptModelError> + Send + Sync;
struct InMemoryChoice {
    memory_only: bool,
    created_at_ms: i64,
    model: ModelRef,
    name: Option<String>,
}

/// 会话身份由会话服务核验，写入由 session-meta 提交到转录。
#[derive(Clone)]
pub struct TranscriptModelStore {
    sessions: ServiceRef<SessionService>,
    metadata: ServiceRef<SessionMetaService>,
    writes: Arc<Mutex<()>>,
    publisher: Option<cordis_plugin_sdk::PluginRunContext>,
    pending: Option<Arc<PendingCheck>>,
    initial: Arc<std::sync::Mutex<HashMap<SessionId, InMemoryChoice>>>,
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
    pub(crate) fn enable_notifications(&mut self, context: cordis_plugin_sdk::PluginRunContext) {
        self.publisher = Some(context);
    }

    fn notify_changed(&self, id: &SessionId, model: &ModelRef) {
        use cac_llm_contracts::events::envelope;
        use model_selection_contracts::events::{SessionModelChanged, SessionModelChangedEvent};
        let Some(publisher) = &self.publisher else {
            return;
        };
        let event = envelope::<SessionModelChangedEvent, _>(
            crate::PLUGIN_ID,
            SessionModelChanged {
                model_id: model.model_id.clone(),
                provider_id: model.provider_id.clone(),
            },
        )
        .with_visibility(SessionModelChangedEvent::VISIBILITY)
        .with_session_id(id.to_string());
        if publisher.emit::<SessionModelChangedEvent>(event).is_err() {
            agent_telemetry::event!(Warn, "failed to emit session model change");
            tracing::warn!("failed to emit session model change");
        }
    }

    pub fn new(
        sessions: ServiceRef<SessionService>,
        metadata: ServiceRef<SessionMetaService>,
    ) -> Self {
        Self {
            sessions,
            metadata,
            writes: Arc::new(Mutex::new(())),
            publisher: None,
            pending: None,
            initial: Default::default(),
        }
    }

    /// The host owns transcript materialization. Keep the initial choice visible
    /// in memory until the first durable message, without creating an empty file.
    pub fn with_pending_transcripts(
        mut self,
        check: impl Fn(&SessionId) -> Result<bool, TranscriptModelError> + Send + Sync + 'static,
    ) -> Self {
        self.pending = Some(Arc::new(check));
        self
    }

    fn pending(&self, id: &SessionId) -> Result<bool, TranscriptModelError> {
        self.pending.as_ref().map_or(Ok(false), |check| check(id))
    }

    fn choices(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, InMemoryChoice>> {
        self.initial
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn forget(&self, id: &SessionId) {
        self.choices().remove(id);
    }

    pub(crate) async fn materialized(&self, id: &SessionId) -> Result<(), TranscriptModelError> {
        if !self
            .choices()
            .get(id)
            .is_some_and(|choice| !choice.memory_only)
            || self.pending(id)?
        {
            return Ok(());
        }
        let session = self.session(id).await?;
        let created_at_ms = session.created_at_ms().await?;
        let _serial = self.writes.lock().await;
        let Some((model, name)) = self
            .choices()
            .get(id)
            .filter(|choice| !choice.memory_only && choice.created_at_ms == created_at_ms)
            .map(|choice| (choice.model.clone(), choice.name.clone()))
        else {
            return Ok(());
        };
        session.persist(&model, name, true).await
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

fn selection_value(model: &ModelRef, name: Option<&str>) -> Result<Value, TranscriptModelError> {
    let mut value = serde_json::to_value(model).map_err(|_| TranscriptModelError::Unavailable)?;
    value["version"] = Value::from(SELECTION_VERSION);
    if let Some(name) = name {
        value["model_name"] = Value::String(name.to_owned());
    }
    Ok(value)
}

impl TranscriptModelSession<'_> {
    // Only in-memory choices need an incarnation check when an ID is reused.
    async fn created_at_ms(&self) -> Result<i64, TranscriptModelError> {
        let id = self.id.clone();
        let session = self
            .store
            .sessions
            .call_async(|service, _| async move { service.api.get_session(&id).await })
            .await
            .map_err(|_| TranscriptModelError::Unavailable)?
            .map_err(session_error)?;
        i64::try_from(session.info.time.created.unwrap_or(0))
            .map_err(|_| TranscriptModelError::Unavailable)
    }

    pub(crate) fn memory_only(&self) -> Result<bool, TranscriptModelError> {
        match self
            .store
            .sessions
            .call(|service, _| service.api.is_persistence_disabled(&self.id))
            .map_err(|_| TranscriptModelError::Unavailable)?
        {
            Ok(disabled) => Ok(disabled),
            // Historical sessions need not be open to be read or changed.
            Err(SessionError::NotFound) => Ok(false),
            Err(_) => Err(TranscriptModelError::Unavailable),
        }
    }

    pub async fn get(&self) -> Result<Option<ModelRef>, TranscriptModelError> {
        self.value().await?.map(decode_model).transpose()
    }

    pub(crate) async fn value(&self) -> Result<Option<Value>, TranscriptModelError> {
        if self.memory_only()? {
            return self.in_memory_value().await;
        }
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
        match value {
            Some(_) => Ok(value),
            None => self.in_memory_value().await,
        }
    }

    async fn in_memory_value(&self) -> Result<Option<Value>, TranscriptModelError> {
        if !self.store.choices().contains_key(&self.id) {
            return Ok(None);
        }
        let created_at_ms = self.created_at_ms().await?;
        self.store
            .choices()
            .get(&self.id)
            .filter(|choice| choice.created_at_ms == created_at_ms)
            .map(|choice| selection_value(&choice.model, choice.name.as_deref()))
            .transpose()
    }

    pub async fn set(
        &self,
        model: &ModelRef,
        name: Option<String>,
    ) -> Result<(), TranscriptModelError> {
        let serial = self.store.writes.lock().await;
        // A pending creation may only have an in-memory choice. An explicit
        // selection must still materialize it before the first prompt.
        let unchanged = matches!(self.get().await, Ok(Some(ref saved)) if saved == model);
        if unchanged && !self.store.choices().contains_key(&self.id) {
            return Ok(());
        }
        self.commit(model, name, false).await?;
        drop(serial);
        if !unchanged {
            self.store.notify_changed(&self.id, model);
        }
        Ok(())
    }

    /// 缺省值和创建事件都不能覆盖已经提交的切模，以锁内读到的实际值为准。
    pub(crate) async fn fill(
        &self,
        model: ModelRef,
        name: Option<String>,
        active_only: bool,
    ) -> Result<ModelRef, TranscriptModelError> {
        let serial = self.store.writes.lock().await;
        if let Some(saved) = self.get().await? {
            return Ok(saved);
        }
        self.commit(&model, name, active_only).await?;
        // A later materialization only persists this choice and must not notify again.
        drop(serial);
        self.store.notify_changed(&self.id, &model);
        Ok(model)
    }

    async fn commit(
        &self,
        model: &ModelRef,
        model_name: Option<String>,
        active_only: bool,
    ) -> Result<(), TranscriptModelError> {
        let memory_only = self.memory_only()?;
        if memory_only || (active_only && self.store.pending(&self.id)?) {
            let created_at_ms = self.created_at_ms().await?;
            self.store.choices().insert(
                self.id.clone(),
                InMemoryChoice {
                    memory_only,
                    model: model.clone(),
                    name: model_name.clone(),
                    created_at_ms,
                },
            );
            // A first message may have raced with the insertion and its event already fired.
            if memory_only || self.store.pending(&self.id)? {
                return Ok(());
            }
        }
        self.persist(model, model_name, active_only).await
    }

    async fn persist(
        &self,
        model: &ModelRef,
        model_name: Option<String>,
        active_only: bool,
    ) -> Result<(), TranscriptModelError> {
        let value = selection_value(model, model_name.as_deref())?;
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
                    // 切模也可作用于重启后还没有打开的历史会话。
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
        self.store.forget(&self.id);
        Ok(())
    }
}
