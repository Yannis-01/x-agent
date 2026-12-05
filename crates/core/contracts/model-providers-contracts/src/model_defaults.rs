//! Core-local settings controls shared by Custom, the HTTPS provider and the inference bridge.

use core_contracts::{CustomModelGateway, ModelAdapter};
use model_access_contracts::inference::{CallControls, CallParams, LowEffort, ThinkingConfig};
use serde::{Deserialize, Serialize};
use std::{future::Future, io, sync::Arc};

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModelDefaults {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_thinking: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningEffort {
    Low,
    High,
    Max,
}

impl ReasoningEffort {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::High => "high",
            Self::Max => "max",
        }
    }
}

impl ModelDefaults {
    pub fn validate(&self, output_limit: Option<u32>) -> io::Result<()> {
        if self
            .temperature
            .is_some_and(|value| !(0.0..=2.0).contains(&value))
            || self
                .top_p
                .is_some_and(|value| !(0.0..=1.0).contains(&value))
            || self
                .max_output_tokens
                .is_some_and(|value| value == 0 || output_limit.is_some_and(|limit| value > limit))
            || (self.enable_thinking == Some(false) && self.reasoning_effort.is_some())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid model defaults",
            ));
        }
        Ok(())
    }
}

/// A gateway that can freeze validated settings alongside the model adapter.
pub trait SettingsModelGateway: CustomModelGateway {
    fn model_with_defaults(
        &self,
        id: &str,
        defaults: ModelDefaults,
        output_limit: Option<u32>,
    ) -> io::Result<Arc<dyn ModelAdapter>> {
        defaults.validate(output_limit)?;
        if defaults != ModelDefaults::default() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "model defaults are unavailable for this gateway",
            ));
        }
        self.model_adapter(id)
    }
}

/// Carries the typed call controls across the current kernel request compatibility port.
#[derive(Clone, Default)]
pub struct RequestOverrides {
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub stop: Option<Vec<String>>,
    pub max_output_tokens: Option<u32>,
    pub thinking: Option<ThinkingConfig>,
    pub reasoning_effort: Option<String>,
    pub remaining_context_tokens: Option<u64>,
}

tokio::task_local! {
    static REQUEST_OVERRIDES: RequestOverrides;
}

impl RequestOverrides {
    pub fn from_call(
        controls: &CallControls,
        params: &CallParams,
        remaining_context_tokens: Option<u64>,
    ) -> Self {
        Self {
            temperature: controls.temperature.or(params.temperature),
            top_p: controls.top_p.or(params.top_p),
            stop: controls.stop.clone(),
            max_output_tokens: controls.max_output_tokens_override.or(params.max_tokens),
            thinking: controls.thinking,
            remaining_context_tokens,
            reasoning_effort: controls
                .effort_value
                .as_ref()
                .map(|value| value.0.clone())
                .or_else(|| {
                    (params.reasoning_effort_override == Some(LowEffort::Low)).then(|| "low".into())
                }),
        }
    }

    pub async fn scope<F: Future>(&self, future: F) -> F::Output {
        REQUEST_OVERRIDES.scope(self.clone(), future).await
    }

    pub fn current() -> Self {
        REQUEST_OVERRIDES.try_with(Clone::clone).unwrap_or_default()
    }
}
