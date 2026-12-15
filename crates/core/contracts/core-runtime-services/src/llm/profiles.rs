//! A host-owned binding pins a session to its private provider generation.
//! No token, endpoint or provider object enters the transcript or recovery DTO.
use crate::http_server::RequestPrincipal;
use agent_runtime_contracts::execution_and_scheduling::{AgentError, ModelRef, RunAgentRequest};
use cordis_rs::Service;
use model_access_contracts::inference::CoreError;
use model_access_contracts::services::LlmRuntime;
use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    sync::Arc,
};

pub const PROFILE_IDENTITY: &str = "codeagent.session-profile.v1";

pub struct SessionProfile {
    pub identity: String,
    pub owner: Option<String>,
    pub catalog: Option<Arc<LlmRuntime>>,
    pub model: ModelRef,
}

impl SessionProfile {
    pub fn authorized(&self, principal: Option<&RequestPrincipal>) -> bool {
        match principal {
            Some(RequestPrincipal::Launcher) => true,
            Some(RequestPrincipal::Device { owner_id }) => self.owner.as_ref() == Some(owner_id),
            None => false,
        }
    }
}

tokio::task_local! {
    static RUN_PROFILE: Option<(String, String)>;
}

/// Carry only the immutable binding admitted for this run, including later calls in the loop.
pub async fn with_profile<F: Future>(pin: Option<(String, String)>, run: F) -> F::Output {
    RUN_PROFILE.scope(pin, run).await
}

type Lookup = dyn Fn(&str) -> Option<String> + Send + Sync;
pub struct SessionProfiles {
    sessions: BTreeSet<String>,
    profiles: BTreeMap<String, Arc<SessionProfile>>,
    lookup: Arc<Lookup>,
}

impl Service for SessionProfiles {
    const NAME: &'static str = "codeagent.model.session_profiles";
}

impl SessionProfiles {
    pub fn new(
        sessions: BTreeSet<String>,
        profiles: BTreeMap<String, Arc<SessionProfile>>,
        lookup: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            sessions,
            profiles,
            lookup: Arc::new(lookup),
        }
    }

    pub fn catalog_for(&self, session: &str) -> Result<Option<&LlmRuntime>, CoreError> {
        if !self.sessions.contains(session) {
            return Ok(None);
        }
        let pin = RUN_PROFILE
            .try_with(Clone::clone)
            .ok()
            .flatten()
            .filter(|(id, _)| id == session)
            .ok_or(CoreError::PermissionDenied)?;
        let profile = self
            .profiles
            .get(&pin.1)
            .ok_or(CoreError::PermissionDenied)?;
        if !profile.authorized(super::model_route_principal().as_ref()) {
            return Err(CoreError::PermissionDenied);
        }
        profile
            .catalog
            .as_deref()
            .map(Some)
            .ok_or(CoreError::Unavailable {
                code: "MODEL_UNAVAILABLE",
            })
    }

    pub fn bind_request(&self, request: &mut RunAgentRequest) -> Result<(), AgentError> {
        let options = &mut request.agent_options;
        let previous = options.extras.get(PROFILE_IDENTITY);
        if !self.sessions.contains(request.session_id.as_str()) {
            return if previous.is_some() {
                Err(AgentError::ConfigError)
            } else {
                Ok(())
            };
        }
        let identity =
            (self.lookup)(request.session_id.as_str()).ok_or(AgentError::SessionUnavailable)?;
        let profile = self
            .profiles
            .get(&identity)
            .ok_or(AgentError::SessionUnavailable)?;
        if profile.catalog.is_none() || !profile.authorized(super::model_route_principal().as_ref())
        {
            return Err(AgentError::SessionUnavailable);
        }
        if (crate::recovery::current_claim().is_some() || previous.is_some())
            && previous.and_then(|v| v.as_str()) != Some(profile.identity.as_str())
        {
            return Err(AgentError::ConfigError);
        }
        let presenter = &mut options.presenter;
        let chosen = presenter.model.get_or_insert_with(|| profile.model.clone());
        if chosen.model != profile.model.model
            || (!chosen.provider.is_empty() && chosen.provider != profile.model.provider)
        {
            return Err(AgentError::AgentOptionsConflict);
        }
        chosen.provider.clone_from(&profile.model.provider);
        // The text-only provider does not grant ambient process-wide extension authority.
        let policy = presenter.tool_policy.get_or_insert_with(Default::default);
        if policy.allow.as_ref().is_some_and(|tools| !tools.is_empty()) {
            return Err(AgentError::AgentOptionsConflict);
        }
        policy.allow = Some(Vec::new());
        policy.allow_background = Some(false);
        options
            .extras
            .insert(PROFILE_IDENTITY.into(), profile.identity.clone().into());
        Ok(())
    }
}
