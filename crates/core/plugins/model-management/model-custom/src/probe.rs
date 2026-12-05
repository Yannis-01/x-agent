//! Connectivity tests for an active custom model registration.

use crate::CustomModels;
use core_contracts::{CancellationToken, ModelProviderInfo, PublicModelError};
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, CallControls, CallPurpose, ContentBlock, CoreError, LlmRuntimeApi,
    MessageContent, ModelTargetOptions, PrepareCallOptions, Role,
};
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
    /// Probe the selected model using the host's authorized catalog and call scope.
    pub async fn probe<'a>(
        &self,
        provider_id: String,
        model_id: Option<String>,
        providers: impl FnOnce() -> Vec<ModelProviderInfo>,
        runtime: impl FnOnce(Instant) -> Result<Box<dyn LlmRuntimeApi + 'a>, CoreError>,
        provider_unavailable: impl FnOnce(&str) -> &'static str,
    ) -> Result<ProbeReply, ProbeError> {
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
        let prepared = runtime
            .prepare_call(
                Some(PrepareCallOptions {
                    target: Some(ModelTargetOptions {
                        route: Some(provider_id),
                        model_id: Some(model_id),
                    }),
                    controls: Some({
                        let mut controls = CallControls::default();
                        controls.max_output_tokens_override = Some(PROBE_TOKEN_BUDGET);
                        controls
                    }),
                }),
                None,
            )
            .await
            .map_err(|_| ProbeError::Failed("model is unavailable"))?;
        let reply = prepared
            .complete(AdapterCall {
                messages: vec![AdapterMessage {
                    role: Role::User,
                    content: MessageContent::Text("Say 'Hello!' in exactly one word.".into()),
                }],
                system: Vec::new(),
                tools: Vec::new(),
                metadata: Default::default(),
                purpose: CallPurpose::Probe,
                budget: None,
                task_budget: None,
                signal: CancellationToken::new(),
            })
            .await
            .map_err(|error| {
                ProbeError::CallFailed(error.into_kernel_failure().to_public_error())
            })?;
        match reply.content.as_slice() {
            [ContentBlock::Text { text, .. }] if !text.trim().is_empty() => Ok(ProbeReply {
                text: text.trim().to_owned(),
                elapsed_ms: started.elapsed().as_millis() as u64,
            }),
            _ => Err(ProbeError::Failed("model returned no text")),
        }
    }
}
