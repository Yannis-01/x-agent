//! Core-local settings controls shared by Custom, the HTTPS provider and the inference bridge.

use core_contracts::{
    CustomModelGateway, ErrorCategory, ModelAdapter, ModelAdapterIdentity, ModelRef,
    ModelRouteScope,
};
use model_access_contracts::inference::{CallControls, ThinkingConfig};
use serde::{Deserialize, Serialize};
use std::{future::Future, io, pin::Pin, sync::Arc};

/// Catalog values resolved for a bound model before merging request controls.
#[derive(Default)]
pub struct ResolvedCallDefaults {
    /// The configured controls available to fill omitted request fields.
    pub controls: CallControls,
}

/// Asynchronous result of a model call defaults lookup.
pub type ModelCallDefaultsFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ResolvedCallDefaults, ErrorCategory>> + Send + 'a>>;

/// Reads the configured controls for an already authorized and bound model.
pub trait ModelCallDefaultsReader: Send + Sync {
    /// A failed discovery in this scope. Callers must independently check for usable routes.
    fn catalog_fetch_failed(&self, _scope: Option<&ModelRouteScope>) -> bool {
        false
    }

    /// Looks up defaults for the bound adapter identity and optional workspace scope.
    fn get<'a>(
        &'a self,
        model: &'a ModelRef,
        scope: Option<&'a ModelRouteScope>,
        identity: &'a ModelAdapterIdentity,
    ) -> ModelCallDefaultsFuture<'a>;
}

/// Cordis service for resolving model call defaults.
pub struct ModelCallDefaults(pub Arc<dyn ModelCallDefaultsReader>);

impl cordis_rs::Service for ModelCallDefaults {
    const NAME: &'static str = "codeagent.model.call-defaults";
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModelDefaults {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    /// Sequences that the upstream may use to stop generation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_thinking: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(rename = "thinkingFormat", skip_serializing_if = "Option::is_none")]
    pub thinking_format: Option<ThinkingFormat>,
    /// Parse a leading `<think>` or `<thinking>` block in structured Chat responses.
    #[serde(rename = "reasoningTags", skip_serializing_if = "Option::is_none")]
    pub reasoning_tags: Option<bool>,
    /// Allow verified, unsigned assistant reasoning in subsequent Chat tool requests.
    #[serde(rename = "replayReasoning", skip_serializing_if = "Option::is_none")]
    pub replay_reasoning: Option<bool>,
    #[serde(
        rename = "reasoningEffortNone",
        skip_serializing_if = "Option::is_none"
    )]
    pub reasoning_effort_none: Option<bool>,
    /// Optional request controls from settings, used to seed the model catalog.
    #[serde(rename = "callControls", skip_serializing_if = "Option::is_none")]
    pub call_controls: Option<CallControls>,
}

/// The reasoning fields accepted by a Chat Completions endpoint.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingFormat {
    OpenAi,
    DeepSeek,
    Qwen,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningEffort {
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl ReasoningEffort {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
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
            || self
                .call_controls
                .as_ref()
                .and_then(|controls| controls.max_output_tokens_override)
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

/// An upstream catalog entry and any advertised Chat reasoning format.
#[derive(Debug)]
pub struct DiscoveredModel {
    pub id: String,
    pub thinking_format: Option<ThinkingFormat>,
}

pub type ModelDiscoveryFuture<'a> =
    Pin<Box<dyn Future<Output = io::Result<Vec<DiscoveredModel>>> + Send + 'a>>;

/// Private request configuration pinned to one provider. Keep it out of catalog
/// serialization, debug output and model defaults returned to clients.
#[derive(Default, PartialEq)]
pub struct RequestExtensions {
    pub body: serde_json::Map<String, serde_json::Value>,
    pub metadata: serde_json::Map<String, serde_json::Value>,
    pub metadata_passthrough: bool,
    pub allow_environment: bool,
}

/// A gateway that can freeze validated settings alongside the model adapter.
pub trait SettingsModelGateway: CustomModelGateway {
    /// Explicit models are registered separately. Gateways can report conflicts
    /// with their advertised protocols without treating them as discovered.
    fn discover_models_for<'a>(&'a self, _configured: &'a [String]) -> ModelDiscoveryFuture<'a> {
        self.discover_models()
    }

    fn discover_models(&self) -> ModelDiscoveryFuture<'_> {
        let listed = self.list_models();
        Box::pin(async move {
            Ok(listed
                .await?
                .into_iter()
                .map(|id| DiscoveredModel {
                    id,
                    thinking_format: None,
                })
                .collect())
        })
    }

    /// Gateways without an extension encoder must not forward unknown provider options.
    fn model_with_extensions(
        &self,
        id: &str,
        defaults: ModelDefaults,
        output_limit: Option<u32>,
        _extensions: Arc<RequestExtensions>,
    ) -> io::Result<Arc<dyn ModelAdapter>> {
        self.model_with_defaults(id, defaults, output_limit)
    }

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
    /// The merged controls carried through to the upstream request encoder.
    pub controls: CallControls,
}

tokio::task_local! {
    static REQUEST_OVERRIDES: RequestOverrides;
}

impl RequestOverrides {
    pub fn from_call(controls: &CallControls, remaining_context_tokens: Option<u64>) -> Self {
        Self {
            temperature: controls.temperature,
            top_p: controls.top_p,
            stop: controls.stop.clone(),
            max_output_tokens: controls.max_output_tokens_override,
            thinking: controls.thinking,
            remaining_context_tokens,
            controls: controls.clone(),
            reasoning_effort: controls.effort_value.as_ref().map(|value| value.0.clone()),
        }
    }

    pub async fn scope<F: Future>(&self, future: F) -> F::Output {
        REQUEST_OVERRIDES.scope(self.clone(), future).await
    }

    pub fn current() -> Self {
        REQUEST_OVERRIDES.try_with(Clone::clone).unwrap_or_default()
    }
}
