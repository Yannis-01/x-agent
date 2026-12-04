use super::{LoopContext, LoopEngine};
use agent_runtime_contracts::execution_and_scheduling::LoopErrorReason;
use context_management_contracts::{
    SessionId,
    context::{ContextApi, ContextContext, RequestContext, ViewError, service::ContextService},
    pending_deps::QuerySource,
};
use cordis_plugin_sdk::ServiceLookupError;
use core_contracts::ModelRef;
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, CallParams, CallPurpose, MessageContent, Role, SystemBlock,
};

impl LoopEngine {
    pub(super) async fn context_assembly(
        &self,
        ctx: &mut LoopContext,
    ) -> Result<(), (LoopErrorReason, String)> {
        let session_id = &ctx.input.session_id;
        let agent = &ctx.input.agent_context;
        let signal = ctx.input.cancellation.clone();
        let query_source = if agent.parent_agent_id.is_some() {
            "subagent"
        } else {
            "main"
        };
        let model = ModelRef {
            provider_id: agent.model.provider.clone(),
            model_id: agent.model.model.clone(),
        };
        let snapshot = tokio::select! {
            biased;
            () = signal.cancelled() => return Err((LoopErrorReason::Cancelled, "cancelled".into())),
            result = self.lookup_request_context(
                session_id, model, QuerySource(query_source.into()),
            ) => result?,
        };
        let (mut messages, system, tools) = if let Some(snapshot) = snapshot {
            (snapshot.messages, snapshot.system, snapshot.tools)
        } else {
            let system = (!agent.system_prompt.is_empty())
                .then(|| SystemBlock {
                    text: agent.system_prompt.clone(),
                    cache_control: None,
                })
                .into_iter()
                .collect();
            (Vec::new(), system, Vec::new())
        };
        if let Some(history) = &self.conversation_history {
            messages.extend(history.messages(session_id));
        }
        messages.push(AdapterMessage {
            role: Role::User,
            content: MessageContent::Text(ctx.input.prompt.text.clone()),
        });
        messages.extend_from_slice(&ctx.model_history);
        let mut metadata = model_access_contracts::inference::CallMetadata::default();
        metadata.query_source = Some(query_source.into());
        let mut params = CallParams::default();
        params.max_tokens = agent
            .model
            .max_tokens
            .map(|n| u32::try_from(n).unwrap_or(u32::MAX));
        ctx.request = Some(AdapterCall {
            messages,
            system,
            tools,
            metadata,
            signal,
            params,
            purpose: CallPurpose::Primary,
            budget: None,
            task_budget: None,
        });
        Ok(())
    }

    async fn lookup_request_context(
        &self,
        session_id: &SessionId,
        model: ModelRef,
        query_source: QuerySource,
    ) -> Result<Option<RequestContext>, (LoopErrorReason, String)> {
        let Some(plugin_ctx) = &self.plugin_ctx else {
            return Ok(None);
        };
        let service = match plugin_ctx.get::<ContextService>() {
            Ok(service) => service,
            Err(ServiceLookupError::Missing { .. } | ServiceLookupError::Undeclared { .. }) => {
                return Ok(None);
            }
            Err(error) => return Err((LoopErrorReason::HandlerFailed, error.to_string())),
        };
        service
            .call_async(|service, _| async move {
                request_context(service.api.as_ref(), session_id, model, query_source).await
            })
            .await
            .map_err(|error| (LoopErrorReason::HandlerFailed, error.to_string()))?
            .map(Some)
            .map_err(context_error)
    }
}

async fn request_context(
    api: &dyn ContextApi,
    session_id: &SessionId,
    model: ModelRef,
    query_source: QuerySource,
) -> Result<RequestContext, ViewError> {
    session_context(api, session_id)
        .await?
        .get_request_context(session_id, None, model, query_source)
        .await
}

async fn session_context(
    api: &dyn ContextApi,
    session_id: &SessionId,
) -> Result<ContextContext, ViewError> {
    if let Some(context) = api.get_session_context(session_id).await? {
        return Ok(context);
    }
    match api.create_session_context(session_id).await {
        Err(ViewError::SessionAlreadyExists) => api
            .get_session_context(session_id)
            .await?
            .ok_or(ViewError::SessionNotFound),
        result => result,
    }
}

fn context_error(error: ViewError) -> (LoopErrorReason, String) {
    let message = match error {
        ViewError::SessionAlreadyExists => "session context already exists",
        ViewError::SessionNotFound => "session context not found",
        ViewError::InvalidRevision => "invalid session context revision",
        ViewError::Internal(_) => "session context unavailable",
    };
    (LoopErrorReason::HandlerFailed, message.into())
}
