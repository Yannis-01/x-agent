//! Connectivity tests for an active custom model registration.

use crate::{CustomModels, ProviderManagement};
use core_contracts::{
    CallContext, CancellationToken, ModelProviderInfo, ModelRouteScope, PublicModelError,
};
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, CallControls, CallPurpose, ContentBlock, CoreError, LlmRuntimeApi,
    MessageContent, ModelTargetOptions, PrepareCallOptions, Role,
};
use model_access_contracts::{LlmRuntimeService, services::LlmRuntime};
use std::time::{Duration, Instant};

// Reasoning also consumes this budget. The runtime clamps it to the model limit.
const PROBE_TOKEN_BUDGET: u32 = 256;

pub struct ProbeReply {
    pub text: String,
    pub elapsed_ms: u64,
}

pub enum ProbeError {
    InvalidModel,
    Failed(&'static str),
    CallFailed(PublicModelError),
}

impl CustomModels {
    /// Checks connectivity using the current registration for an authorized subject and scope.
    pub async fn probe_catalog(
        &self,
        catalog: &LlmRuntime,
        runtime: &LlmRuntimeService,
        management: Option<&ProviderManagement>,
        owner: Option<&str>,
        scope: Option<&ModelRouteScope>,
        target: (String, Option<String>, Option<String>),
    ) -> Result<ProbeReply, ProbeError> {
        self.probe_with_prompt(
            target,
            || scope.map_or_else(|| catalog.providers(), |scope| catalog.providers_for(scope)),
            |deadline| {
                let subject = owner
                    .or_else(|| scope.map(|scope| scope.owner_id.as_str()))
                    .unwrap_or("local-user");
                let mut context = CallContext::new(
                    "provider-probe".into(),
                    "provider-probe".into(),
                    deadline,
                    subject.into(),
                );
                context.workspace_id = scope
                    .and_then(|scope| scope.workspace_id.clone())
                    .map(Into::into);
                runtime.bind(context, scope)
            },
            |provider_id| {
                management.map_or("provider_unavailable", |management| {
                    management.probe_unavailable_reason(scope, provider_id)
                })
            },
        )
        .await
    }

    /// Probe the selected model using the host's authorized catalog and call scope.
    pub async fn probe<'a>(
        &self,
        provider_id: String,
        model_id: Option<String>,
        providers: impl FnOnce() -> Vec<ModelProviderInfo>,
        runtime: impl FnOnce(Instant) -> Result<Box<dyn LlmRuntimeApi + 'a>, CoreError>,
        provider_unavailable: impl FnOnce(&str) -> &'static str,
    ) -> Result<ProbeReply, ProbeError> {
        self.probe_with_prompt(
            (provider_id, model_id, None),
            providers,
            runtime,
            provider_unavailable,
        )
        .await
    }

    async fn probe_with_prompt<'a>(
        &self,
        target: (String, Option<String>, Option<String>),
        providers: impl FnOnce() -> Vec<ModelProviderInfo>,
        runtime: impl FnOnce(Instant) -> Result<Box<dyn LlmRuntimeApi + 'a>, CoreError>,
        provider_unavailable: impl FnOnce(&str) -> &'static str,
    ) -> Result<ProbeReply, ProbeError> {
        let (provider_id, model_id, prompt) = target;
        let Some(_probe) = self.try_probe() else {
            return Err(ProbeError::Failed(
                "another connectivity test is in progress",
            ));
        };
        let Some(provider) = providers()
            .into_iter()
            .find(|provider| provider.id == provider_id)
        else {
            return Err(ProbeError::Failed(provider_unavailable(&provider_id)));
        };
        let model_id = model_id.unwrap_or(provider.default_model);
        if model_id.trim().is_empty() {
            return Err(ProbeError::InvalidModel);
        }

        let started = Instant::now();
        let runtime = runtime(started + Duration::from_secs(30))
            .map_err(|_| ProbeError::Failed("model is unavailable"))?;
        let mut controls = CallControls::default();
        controls.max_output_tokens_override = Some(PROBE_TOKEN_BUDGET);
        let prepared = runtime
            .prepare_call(
                Some(PrepareCallOptions {
                    target: Some(ModelTargetOptions {
                        route: Some(provider_id),
                        model_id: Some(model_id),
                    }),
                    controls: Some(controls),
                }),
                None,
            )
            .await
            .map_err(|_| ProbeError::Failed("model is unavailable"))?;
        let input = AdapterCall {
            messages: vec![AdapterMessage {
                role: Role::User,
                content: MessageContent::Text(
                    prompt
                        .filter(|text| !text.trim().is_empty())
                        .unwrap_or_else(|| "Say 'Hello!' in exactly one word.".into()),
                ),
            }],
            system: Vec::new(),
            tools: Vec::new(),
            metadata: Default::default(),
            purpose: CallPurpose::Probe,
            budget: None,
            task_budget: None,
            signal: CancellationToken::new(),
        };
        let reply = prepared.complete(input).await.map_err(|error| {
            ProbeError::CallFailed(error.into_kernel_failure().to_public_error())
        })?;
        let text: String = reply
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let text = text.trim();
        if text.is_empty() {
            return Err(ProbeError::Failed("model returned no text"));
        }
        Ok(ProbeReply {
            text: text.to_owned(),
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }
}
