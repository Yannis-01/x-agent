//! Session model persistence for authenticated native clients on the loopback listener.

use crate::{RequestIdentity, ServerState};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, ModelRef as RunModelRef, RunAgentReceipt, RunAgentRequest,
};
use codeagent_plugin_model_selection::TranscriptModelError;
use cordis_rs::ServiceRef;
use core_contracts::{ModelRef, ModelRouteScope};
use core_runtime_services::prompt_model::{
    PromptModelAdmission, PromptModelCompatibility, PromptModelRuntimeService,
};
use futures_util::future::BoxFuture;
use model_access_contracts::ModelSelectionCatalog;
use std::{
    hash::{BuildHasher, RandomState},
    sync::Arc,
};
use tokio::sync::Mutex;

#[derive(Clone)]
pub(super) struct PromptModels {
    runtime: ServiceRef<PromptModelRuntimeService>,
    // Bound memory usage even when a client submits many distinct session IDs.
    admissions: Arc<[Mutex<()>; 32]>,
    hasher: RandomState,
}

impl PromptModels {
    pub(super) fn new(runtime: ServiceRef<PromptModelRuntimeService>) -> Self {
        Self {
            runtime,
            admissions: Arc::new(std::array::from_fn(|_| Mutex::new(()))),
            hasher: RandomState::new(),
        }
    }

    pub(super) fn for_request(
        &self,
        state: &ServerState,
        identity: RequestIdentity,
    ) -> PromptModelCompatibility {
        PromptModelCompatibility(Arc::new(PromptAdmission {
            models: self.clone(),
            state: state.clone(),
            identity,
        }))
    }
}

struct PromptAdmission {
    models: PromptModels,
    state: ServerState,
    identity: RequestIdentity,
}

impl PromptModelAdmission for PromptAdmission {
    fn submit(
        &self,
        request: RunAgentRequest,
    ) -> BoxFuture<'_, Result<RunAgentReceipt, AgentError>> {
        Box::pin(async move {
            let port = self
                .state
                .transcript_session_models
                .as_ref()
                .ok_or(AgentError::SessionUnavailable)?;
            let index = self.models.hasher.hash_one(&request.session_id) as usize
                % self.models.admissions.len();
            // Resolve, enqueue and persist in the same order for all compatibility
            // submissions to this session. The host keeps admitted writes alive on disconnect.
            let _admission = self.models.admissions[index].lock().await;
            let selected = request.agent_options.model.as_ref().map(|model| ModelRef {
                provider_id: model.provider.trim().into(),
                model_id: model.model.trim().into(),
            });
            let id = request.session_id.clone();
            port.call_async(|store, _| async move {
                let session = match store.session(&id).await {
                    Ok(session) => Some(session),
                    // Runtime also accepts first prompts for a session it will create.
                    Err(TranscriptModelError::SessionNotFound) => None,
                    Err(TranscriptModelError::Unavailable) => {
                        return Err(AgentError::SessionUnavailable);
                    }
                };
                let saved = match session.as_ref() {
                    Some(session) if selected.is_none() => session
                        .get()
                        .await
                        .map_err(|_| AgentError::SessionUnavailable)?,
                    _ => None,
                };
                let model = self
                    .resolve_model(selected.as_ref(), saved.as_ref())
                    .await?;
                let name = match (selected.as_ref(), &self.state.model_provider_management) {
                    (Some(selection), Some(management)) => management
                        .model_display_name(selection)
                        .map_err(|_| AgentError::SessionUnavailable)?,
                    _ => None,
                };
                let run_model = RunModelRef::new(model.provider_id, model.model_id);
                let receipt = self
                    .models
                    .runtime
                    .call_async(
                        |runtime, _| async move { runtime.0.submit(request, run_model).await },
                    )
                    .await
                    .map_err(|_| AgentError::RuntimeClosed)??;
                if let Some(selection) = selected {
                    let written = match session {
                        Some(session) => session.set(&selection, name).await,
                        None => match store.session(&id).await {
                            Ok(session) => session.set(&selection, name).await,
                            Err(error) => Err(error),
                        },
                    };
                    // The queue already accepted the input. Keep its receipt valid so
                    // a failed preference write does not trigger a duplicate prompt.
                    if written.is_err() {
                        tracing::warn!("accepted prompt model selection could not be saved");
                    }
                }
                Ok(receipt)
            })
            .await
            .map_err(|_| AgentError::SessionUnavailable)?
        })
    }
}

impl PromptAdmission {
    async fn resolve_model(
        &self,
        selected: Option<&ModelRef>,
        saved: Option<&ModelRef>,
    ) -> Result<ModelRef, AgentError> {
        let state = self.state.clone();
        let identity = self.identity.clone();
        let selected = selected.cloned();
        let saved = saved.cloned();
        tokio::task::spawn_blocking(move || {
            let catalog = state
                .model_catalog()
                .ok_or(AgentError::SessionUnavailable)?;
            let routes = identity
                .session_owner()
                .map(|owner| ModelRouteScope::new(owner, None));
            let available = |model: &ModelRef| {
                routes.as_ref().map_or_else(
                    || catalog.is_available(model),
                    |scope| catalog.is_available_for(scope, model),
                )
            };
            if selected.is_some() {
                return selected.filter(available).ok_or(AgentError::InvalidInput);
            }
            if let Some(saved) = saved.filter(available) {
                return Ok(saved);
            }
            let selector = state
                .model_selector()
                .ok_or(AgentError::SessionUnavailable)?;
            codeagent_plugin_cac_llm::initial_transcript_model(
                catalog,
                selector,
                identity.admission_scope(),
                routes.as_ref(),
            )
            .map_err(|_| AgentError::SessionUnavailable)
        })
        .await
        .map_err(|_| AgentError::SessionUnavailable)?
    }
}
