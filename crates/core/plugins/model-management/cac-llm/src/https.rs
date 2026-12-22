//! 将固定的 HTTPS 模型路由接到 cac-llm 的协议和传输运行时。

use crate::hooks::{self, ModelHookBus};
use crate::transport::{self, GatewayClient, gateway_endpoint, http_client, https_client};
use agent_codec_openai_chat::streaming::UsageMode;
use agent_model_inference_support::{
    WireModelControls,
    gateway_address::{allow_insecure_model_http, parse_gateway_uri},
    sse::{checked_body, read_bytes},
};
use bytes::Bytes;
use core_contracts::{
    CallContext, CustomModelGateway, ErrorCategory, KernelModelProvider, KernelModelRequest,
    Modality, ModelAdapter, ModelAdapterIdentity, ModelCapabilities, ModelChunk, ModelChunkStream,
    ModelFailure, ModelFailureDetail, ModelListFuture, ModelReply, TextProviderIdentity,
};
use futures_util::StreamExt;
use http::{HeaderMap, HeaderName, HeaderValue, Request, Uri, header};
use http_body_util::Full;
use model_access_contracts::inference::ThinkingConfig;
use model_providers_contracts::model_defaults::{
    DiscoveredModel, ModelDefaults, ModelDiscoveryFuture, RequestExtensions, RequestOverrides,
    SettingsModelGateway,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    io,
    sync::Arc,
    time::Duration,
};

mod dispatch;
mod extensions;
mod reasoning;
use agent_model_inference_support::reasoning_history;
mod registry;
mod thinking;
use registry::RegisteredCodec;
pub use registry::{HttpsCodecRegistry, HttpsModelProtocol};

const MODEL_LIST_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Default)]
pub(crate) struct GatewayRequestOptions {
    headers: HeaderMap,
    temperature: Option<f64>,
    top_p: Option<f64>,
}

impl GatewayRequestOptions {
    pub(crate) fn apply_headers<T>(
        &self,
        mut request: Request<T>,
    ) -> Result<Request<T>, ErrorCategory> {
        for (name, value) in &self.headers {
            request
                .headers_mut()
                .try_insert(name, value.clone())
                .map_err(|_| ErrorCategory::ResourceExhausted)?;
        }
        Ok(request)
    }

    fn update_digest(&self, digest: &mut Sha256) {
        if !self.headers.is_empty() {
            digest.update(b"\0gateway-request-headers\0");
            let mut headers: Vec<_> = self.headers.iter().collect();
            headers.sort_unstable_by(|(left, _), (right, _)| left.as_str().cmp(right.as_str()));
            for (name, value) in headers {
                digest.update(name.as_str().as_bytes());
                digest.update([0]);
                digest.update(value.as_bytes());
                digest.update([0]);
            }
        }
        if let Some(temperature) = self.temperature {
            digest.update(b"\0gateway-temperature\0");
            digest.update(temperature.to_bits().to_be_bytes());
        }
        if let Some(top_p) = self.top_p {
            digest.update(b"\0gateway-top-p\0");
            digest.update(top_p.to_bits().to_be_bytes());
        }
    }
}

#[derive(Clone, Copy)]
enum ResponseFormat {
    Json,
    EventStream,
}

#[derive(Clone)]
pub struct HttpsModelProvider {
    error_mapper: Option<Arc<dyn model_access_contracts::inference::ProviderErrorMapper>>,
    reasoning: Arc<reasoning::Capabilities>,
    client: GatewayClient,
    endpoint: Uri,
    base: Option<Uri>,
    model: String,
    bearer: HeaderValue,
    request_options: Arc<GatewayRequestOptions>,
    disable_thinking: bool,
    defaults: ModelDefaults,
    extensions: Option<Arc<RequestExtensions>>,
    history: Option<Arc<reasoning_history::History>>,
    custom_output_budget: bool,
    configured_output_limit: Option<u32>,
    usage_mode: UsageMode,
    profile: Arc<str>,
    codec: Arc<RegisteredCodec>,
    codecs: Option<HttpsCodecRegistry>,
    format: ResponseFormat,
    hooks: Option<Arc<ModelHookBus>>,
}

impl HttpsModelProvider {
    /// Bind provider-specific rules to this adapter and its in-flight clones.
    pub fn with_error_mapper(
        mut self,
        mapper: Arc<dyn model_access_contracts::inference::ProviderErrorMapper>,
    ) -> Self {
        self.error_mapper = Some(mapper);
        self
    }
    /// 本次调用使用的 hook 入口：显式绑定优先，否则使用当前插件代次。
    pub(super) fn hook_bus(&self) -> Option<Arc<ModelHookBus>> {
        self.hooks.clone().or_else(hooks::current)
    }

    #[cfg(test)]
    fn request(
        &self,
        request: &KernelModelRequest<'_>,
        format: ResponseFormat,
    ) -> Result<Request<Full<Bytes>>, ModelFailure> {
        let context = CallContext::new(
            "test".into(),
            "test".into(),
            std::time::Instant::now() + Duration::from_secs(30),
            "test".into(),
        );
        let encoded = self
            .encode_call(self.codec.codec.as_ref(), request, &context, format)
            .map_err(model_access_contracts::inference::CallFailure::into_kernel_failure)?;
        Ok(transport::model_request(
            self.base.as_ref(),
            &self.endpoint,
            &self.bearer,
            &self.request_options,
            encoded,
        )?)
    }

    #[cfg(test)]
    fn encode(
        &self,
        request: &KernelModelRequest<'_>,
        format: ResponseFormat,
    ) -> Result<Bytes, ModelFailure> {
        let context = CallContext::new(
            "test".into(),
            "test".into(),
            std::time::Instant::now() + Duration::from_secs(30),
            "test".into(),
        );
        self.encode_call(self.codec.codec.as_ref(), request, &context, format)
            .map(|request| Bytes::from(request.body))
            .map_err(model_access_contracts::inference::CallFailure::into_kernel_failure)
    }

    fn with_model_defaults(
        mut self,
        defaults: ModelDefaults,
        output_limit: Option<u32>,
    ) -> io::Result<Self> {
        let capabilities = self.model_capabilities();
        let output_limit = output_limit.or(capabilities.max_output_tokens);
        defaults.validate(output_limit)?;
        if self.codec.builtin != Some(HttpsModelProtocol::OpenAiChat)
            && (defaults.thinking_format.is_some() || defaults.reasoning_effort_none.is_some())
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "thinkingFormat and reasoningEffortNone require Chat Completions",
            ));
        }
        if self.codec.builtin.is_none()
            && capabilities.protocol.thinking == core_contracts::ThinkingSupport::None
            && (defaults.enable_thinking.is_some() || defaults.reasoning_effort.is_some())
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the model protocol does not support thinking controls",
            ));
        }
        self.defaults = defaults;
        self.custom_output_budget = self.codec.builtin.is_some();
        self.configured_output_limit = output_limit;
        Ok(self)
    }

    fn output_budget(
        &self,
        overrides: &RequestOverrides,
        budget: u64,
        env_limit: Option<u32>,
    ) -> u64 {
        // 32000 只是自定义模型的缺省值，不作为续写上限。保留调用方更小的预算。
        let requested = overrides
            .max_output_tokens
            .or(env_limit)
            .or(self.defaults.max_output_tokens)
            .or(self.configured_output_limit);
        let fallback = if self.custom_output_budget {
            overrides
                .remaining_context_tokens
                .unwrap_or(u64::MAX)
                .min(32_000)
        } else {
            budget
        };
        let mut limit = requested.map_or(fallback, u64::from).min(budget);
        if let Some(cap) = self.configured_output_limit {
            limit = limit.min(u64::from(cap));
        }
        if let Some(cap) = env_limit {
            limit = limit.min(u64::from(cap));
        }
        limit
    }

    fn wire_controls(&self, budget: u64) -> Result<WireModelControls, ModelFailure> {
        let overrides = RequestOverrides::current();
        let env_limit = if self.custom_output_budget {
            crate::env_access::max_output_tokens()
        } else {
            None
        };
        let limit = self.output_budget(&overrides, budget, env_limit);
        let chat = self.codec.builtin == Some(HttpsModelProtocol::OpenAiChat);
        let explicit_thinking = overrides
            .thinking
            .map(|thinking| thinking != ThinkingConfig::Disabled);
        let enable_thinking = explicit_thinking
            .or_else(|| {
                overrides
                    .reasoning_effort
                    .as_deref()
                    .map(|effort| !chat || effort != "none")
            })
            .or(self.defaults.enable_thinking)
            .or(self.disable_thinking.then_some(false));
        let reasoning_effort = overrides.reasoning_effort.or_else(|| {
            (enable_thinking != Some(false))
                .then_some(self.defaults.reasoning_effort)
                .flatten()
                .map(|effort| effort.as_str().to_owned())
        });
        let active_effort = reasoning_effort
            .as_deref()
            .filter(|effort| !chat || *effort != "none");
        let temperature = if enable_thinking == Some(true) || active_effort.is_some() {
            None
        } else {
            overrides
                .temperature
                .or(self.defaults.temperature)
                .or(self.request_options.temperature)
        };
        let top_p = overrides
            .top_p
            .or(self.defaults.top_p)
            .or(self.request_options.top_p);
        if limit != u64::MAX
            && overrides
                .remaining_context_tokens
                .is_some_and(|remaining| limit > remaining)
        {
            return Err(ModelFailure::from_detail(
                ModelFailureDetail::OutputLimitExceedsWindow,
            ));
        }
        if temperature.is_some_and(|value| !(0.0..=2.0).contains(&value))
            || top_p.is_some_and(|value| !(0.0..=1.0).contains(&value))
            || (active_effort.is_some() && enable_thinking == Some(false))
        {
            return Err(ErrorCategory::Validation.into());
        }
        Ok(WireModelControls {
            temperature,
            top_p,
            stop: overrides.stop.or_else(|| self.defaults.stop.clone()),
            output_tokens: (limit != u64::MAX).then_some(limit),
            enable_thinking,
            reasoning_effort,
            modern_chat_budget: self.defaults.max_output_tokens.is_some(),
        })
    }

    fn provider_identity(&self) -> TextProviderIdentity {
        // HTTP 分帧方式不影响路由身份，既有 Turn 继续匹配原端点、模型和推理设置。
        let mut digest = Sha256::new();
        digest.update(b"codeagent.https-text.config.v1\0");
        digest.update(self.endpoint.to_string().as_bytes());
        digest.update(b"\0");
        digest.update(self.model.as_bytes());
        digest.update([u8::from(self.disable_thinking)]);
        self.request_options.update_digest(&mut digest);
        if let Some(options) = &self.extensions {
            extensions::update_digest(options, &mut digest);
        }
        if self.defaults != ModelDefaults::default() {
            digest.update(b"\0model-defaults-v1\0");
            if let Ok(encoded) = serde_json::to_vec(&self.defaults) {
                digest.update(encoded);
            }
        }
        if matches!(self.usage_mode, UsageMode::GatewayFinal) {
            digest.update(b"\0gateway-final-usage");
        }
        if self.codec.builtin == Some(HttpsModelProtocol::OpenAiResponses) {
            digest.update(b"\0openai-responses");
        }
        if self.codec.builtin.map(HttpsModelProtocol::profile) != Some(self.profile.as_ref()) {
            digest.update(b"\0protocol-profile\0");
            digest.update(self.profile.as_bytes());
        }
        if matches!(self.format, ResponseFormat::Json) {
            digest.update(b"\0non-streaming");
        }
        TextProviderIdentity {
            plugin_id: "codeagent.provider.https-text".into(),
            plugin_version: env!("CARGO_PKG_VERSION").into(),
            config_digest: digest.finalize().into(),
        }
    }
}

impl ModelAdapter for HttpsModelProvider {
    fn identity(&self) -> ModelAdapterIdentity {
        let identity = self.provider_identity();
        ModelAdapterIdentity {
            text: Some(identity.clone()),
            approval: Some(identity),
            pins_dispatch_configuration: true,
        }
    }

    fn model_capabilities(&self) -> ModelCapabilities {
        let mut capabilities = ModelCapabilities::default();
        capabilities.input_modalities = Some(vec![Modality::Text]);
        capabilities.output_modalities = Some(vec![Modality::Text]);
        capabilities.protocol = self.codec.codec.protocol_features();
        capabilities
    }

    fn protocol_profile(&self) -> Option<&str> {
        Some(&self.profile)
    }

    fn retry_max_attempts(&self) -> std::num::NonZeroU32 {
        // 未声明思考格式的 Chat 路由允许一次参数兼容回退，不自行重发网络错误。
        if self.may_probe_chat_effort() {
            std::num::NonZeroU32::new(2).unwrap()
        } else {
            std::num::NonZeroU32::MIN
        }
    }

    fn supports_stop_sequences(&self) -> bool {
        self.codec.builtin == Some(HttpsModelProtocol::OpenAiChat)
    }

    fn is_active(&self) -> bool {
        let Some(codecs) = &self.codecs else {
            return true;
        };
        codecs
            .resolve(&self.profile)
            .is_some_and(|codec| Arc::ptr_eq(&self.codec, &codec))
    }

    fn preflight(
        &self,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
    ) -> Result<(), ErrorCategory> {
        self.preflight_call(self.codec.codec.as_ref(), request, context, self.format)
    }

    fn stream_structured(
        &self,
        call: model_access_contracts::inference::AdapterCall,
        context: CallContext,
        remaining_tokens: u64,
    ) -> Result<model_access_contracts::inference::ChunkStream, ErrorCategory> {
        Ok(self.structured_stream(call, context, remaining_tokens))
    }

    fn stream<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a> {
        self.stream_call(self.codec.codec.clone(), request, context, self.format)
    }
}

impl KernelModelProvider for HttpsModelProvider {
    fn preflight(
        &self,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
    ) -> Result<(), ErrorCategory> {
        self.preflight_call(
            self.codec.codec.as_ref(),
            request,
            context,
            ResponseFormat::Json,
        )
    }

    fn text_provider_identity(&self) -> Option<TextProviderIdentity> {
        Some(self.provider_identity())
    }

    fn approval_provider_identity(&self) -> Option<TextProviderIdentity> {
        Some(self.provider_identity())
    }

    fn pins_dispatch_configuration(&self) -> bool {
        true
    }

    async fn complete(
        &self,
        request: KernelModelRequest<'_>,
        context: CallContext,
    ) -> Result<ModelReply, ModelFailure> {
        let mut stream = self.stream_call(
            self.codec.codec.clone(),
            request,
            context.clone(),
            ResponseFormat::Json,
        );
        while let Some(chunk) = stream.next().await {
            match chunk {
                ModelChunk::TextDelta { text, .. } => context.emit_token(&text),
                ModelChunk::Finish(result) => return result,
                _ => {}
            }
        }
        Err(agent_model_inference_support::observation::Truncation::InternalStream.failure())
    }
}

/// 同一个受信任的 HTTPS 网关提供目录和模型调用，绑定同一客户端和凭据。
pub struct HttpsModelGateway {
    reasoning_levels: Arc<reasoning::DiscoveredLevels>,
    client: GatewayClient,
    models_endpoint: Uri,
    model_endpoint: Uri,
    base: Uri,
    bearer: HeaderValue,
    request_options: Arc<GatewayRequestOptions>,
    profile: Arc<str>,
    codec: Arc<RegisteredCodec>,
    codecs: HttpsCodecRegistry,
}

impl HttpsModelGateway {
    pub fn is_supported_base_url(value: &str) -> bool {
        parse_gateway_uri(value, allow_insecure_model_http()).is_some()
    }

    /// Discovery and inference must use the same codec, headers and sampling defaults.
    pub fn from_settings(
        base_url: &str,
        bearer: &str,
        profile: &str,
        headers: Option<&BTreeMap<String, String>>,
        temperature: Option<f64>,
        top_p: Option<f64>,
    ) -> io::Result<Self> {
        Self::with_profile(base_url, bearer, profile, HttpsCodecRegistry::builtins())?
            .with_request_options(headers.unwrap_or(&BTreeMap::new()), temperature, top_p)
    }

    pub fn new(base_url: &str, bearer: &str) -> io::Result<Self> {
        Self::with_protocol(base_url, bearer, HttpsModelProtocol::OpenAiChat)
    }

    pub fn with_protocol(
        base_url: &str,
        bearer: &str,
        protocol: HttpsModelProtocol,
    ) -> io::Result<Self> {
        Self::with_profile_and_http_policy(
            base_url,
            bearer,
            protocol.profile(),
            HttpsCodecRegistry::builtins(),
            false,
        )
    }

    /// Opens a configured gateway. The host may opt into explicitly addressed
    /// HTTP gateways with `CODEAGENT_ALLOW_INSECURE_MODEL_HTTP=1`.
    pub fn with_profile(
        base_url: &str,
        bearer: &str,
        profile: &str,
        codecs: &HttpsCodecRegistry,
    ) -> io::Result<Self> {
        Self::with_profile_and_http_policy(
            base_url,
            bearer,
            profile,
            codecs,
            allow_insecure_model_http(),
        )
    }

    fn with_profile_and_http_policy(
        base_url: &str,
        bearer: &str,
        profile: &str,
        codecs: &HttpsCodecRegistry,
        allow_http: bool,
    ) -> io::Result<Self> {
        let base = parse_gateway_uri(base_url, allow_http).ok_or_else(invalid_gateway_url)?;
        let codec = codecs.resolve(profile).ok_or_else(|| {
            io::Error::new(io::ErrorKind::Unsupported, "PROTOCOL_PROFILE_UNREGISTERED")
        })?;
        let suffix = codec.builtin.map_or_else(String::new, |protocol| {
            format!("/{}", protocol.endpoint_path())
        });
        let model_endpoint = gateway_endpoint(&base, &suffix)?;
        Ok(Self {
            models_endpoint: gateway_endpoint(&base, "/models")?,
            reasoning_levels: Arc::default(),
            model_endpoint,
            bearer: parse_bearer(bearer)?,
            request_options: Arc::default(),
            client: if base.scheme() == Some(&http::uri::Scheme::HTTP) {
                http_client()
            } else {
                https_client()
            },
            base,
            profile: profile.into(),
            codec,
            codecs: codecs.clone(),
        })
    }

    /// 配置发现和模型请求共享的请求头，以及模型的网关级采样默认值。
    pub fn with_request_options(
        mut self,
        headers: &BTreeMap<String, String>,
        temperature: Option<f64>,
        top_p: Option<f64>,
    ) -> io::Result<Self> {
        if temperature.is_some_and(|value| !(0.0..=2.0).contains(&value))
            || top_p.is_some_and(|value| !(0.0..=1.0).contains(&value))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid model gateway sampling defaults",
            ));
        }
        self.request_options = Arc::new(GatewayRequestOptions {
            headers: gateway_headers(headers)?,
            temperature,
            top_p,
        });
        Ok(self)
    }

    pub async fn list_models(&self) -> io::Result<Vec<String>> {
        Ok(self
            .catalog(&[])
            .await?
            .into_iter()
            .map(|entry| entry.id)
            .collect())
    }

    async fn catalog(&self, configured: &[String]) -> io::Result<Vec<DiscoveredModel>> {
        let body = tokio::time::timeout(MODEL_LIST_TIMEOUT, async {
            let response = self
                .client
                .request(self.list_request()?, || Ok(()))
                .await
                .map_err(|_| ErrorCategory::Unavailable)?;
            read_bytes(checked_body(response, transport::JSON)?).await
        })
        .await
        .map_err(|_| catalog_error(ErrorCategory::Timeout))?
        .map_err(catalog_error)?;
        let protocol = self.codec.builtin;
        let listed = parse_model_list(&body, protocol, configured)?;
        self.reasoning_levels.refresh(&listed.data);
        Ok(listed.models(protocol))
    }

    pub fn model(&self, model_id: String) -> io::Result<HttpsModelProvider> {
        validate_model_id(&model_id)?;
        Ok(HttpsModelProvider {
            error_mapper: None,
            reasoning: Arc::new(self.reasoning_levels.for_model(&model_id)),
            client: self.client.clone(),
            endpoint: self.model_endpoint.clone(),
            base: Some(self.base.clone()),
            model: model_id,
            bearer: self.bearer.clone(),
            request_options: self.request_options.clone(),
            disable_thinking: false,
            defaults: ModelDefaults::default(),
            extensions: None,
            history: (self.codec.builtin == Some(HttpsModelProtocol::OpenAiChat))
                .then(Default::default),
            custom_output_budget: false,
            configured_output_limit: None,
            usage_mode: UsageMode::GatewayFinal,
            profile: self.profile.clone(),
            codec: self.codec.clone(),
            codecs: Some(self.codecs.clone()),
            format: ResponseFormat::EventStream,
            hooks: None,
        })
    }

    fn list_request(&self) -> Result<Request<Full<Bytes>>, ErrorCategory> {
        let request = Request::get(self.models_endpoint.clone())
            .header(header::AUTHORIZATION, self.bearer.clone())
            .header(header::ACCEPT, transport::JSON)
            .body(Full::new(Bytes::new()))
            .map_err(|_| ErrorCategory::Internal)?;
        self.request_options.apply_headers(request)
    }
}

fn gateway_headers(headers: &BTreeMap<String, String>) -> io::Result<HeaderMap> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid or protected model gateway request header",
        )
    };
    let mut configured = HeaderMap::new();
    for (name, value) in headers {
        let name: HeaderName = name.parse().map_err(|_| invalid())?;
        if matches!(
            name.as_str(),
            "accept"
                | "authorization"
                | "connection"
                | "content-encoding"
                | "content-length"
                | "content-type"
                | "cookie"
                | "expect"
                | "host"
                | "keep-alive"
                | "proxy-authorization"
                | "proxy-connection"
                | "te"
                | "trailer"
                | "transfer-encoding"
                | "upgrade"
        ) {
            return Err(invalid());
        }
        let mut value = HeaderValue::from_str(value).map_err(|_| invalid())?;
        value.set_sensitive(true);
        if configured
            .try_insert(name, value)
            .map_err(|_| invalid())?
            .is_some()
        {
            return Err(invalid());
        }
    }
    Ok(configured)
}

impl SettingsModelGateway for HttpsModelGateway {
    fn discover_models(&self) -> ModelDiscoveryFuture<'_> {
        self.discover_models_for(&[])
    }

    fn discover_models_for<'a>(&'a self, configured: &'a [String]) -> ModelDiscoveryFuture<'a> {
        Box::pin(self.catalog(configured))
    }

    fn model_with_extensions(
        &self,
        id: &str,
        defaults: ModelDefaults,
        output_limit: Option<u32>,
        extensions: Arc<RequestExtensions>,
    ) -> io::Result<Arc<dyn ModelAdapter>> {
        let mut provider = self
            .model(id.to_owned())?
            .with_model_defaults(defaults, output_limit)?;
        if provider.codec.builtin.is_some() {
            provider.extensions = Some(extensions);
        }
        Ok(Arc::new(provider))
    }

    fn model_with_defaults(
        &self,
        id: &str,
        defaults: ModelDefaults,
        output_limit: Option<u32>,
    ) -> io::Result<Arc<dyn ModelAdapter>> {
        Ok(Arc::new(
            self.model(id.to_owned())?
                .with_model_defaults(defaults, output_limit)?,
        ))
    }
}

impl CustomModelGateway for HttpsModelGateway {
    fn list_models(&self) -> ModelListFuture<'_> {
        Box::pin(HttpsModelGateway::list_models(self))
    }

    fn model_adapter(&self, id: &str) -> io::Result<Arc<dyn ModelAdapter>> {
        self.model_with_defaults(id, ModelDefaults::default(), None)
    }
}

#[derive(Deserialize)]
struct ModelList {
    data: Vec<ModelEntry>,
}

#[derive(Deserialize)]
struct ModelEntry {
    id: String,
    #[serde(default)]
    supported_parameters: serde_json::Value,
    #[serde(default)]
    supported_reasoning_efforts: serde_json::Value,
    #[serde(default)]
    supported_protocols: serde_json::Value,
}

impl ModelEntry {
    // Optional gateway extension. Only a complete, understood list can rule out a protocol.
    fn excludes(&self, protocol: HttpsModelProtocol) -> bool {
        let Some(names) = self.supported_protocols.as_array() else {
            return false;
        };
        !names.is_empty()
            && names.iter().all(|name| {
                let Some(name) = name.as_str() else {
                    return false;
                };
                match name.trim().to_ascii_lowercase().as_str() {
                    "chat" => protocol != HttpsModelProtocol::OpenAiChat,
                    "response" | "responses" => protocol != HttpsModelProtocol::OpenAiResponses,
                    "anthropic" => true,
                    _ => false,
                }
            })
    }
}

#[cfg(test)]
fn decode_model_list(
    body: &[u8],
    protocol: Option<HttpsModelProtocol>,
    configured: &[String],
) -> io::Result<Vec<DiscoveredModel>> {
    Ok(parse_model_list(body, protocol, configured)?.models(protocol))
}

fn parse_model_list(
    body: &[u8],
    protocol: Option<HttpsModelProtocol>,
    configured: &[String],
) -> io::Result<ModelList> {
    let mut listed: ModelList =
        serde_json::from_slice(body).map_err(|_| catalog_error(ErrorCategory::Validation))?;
    // An empty upstream response must not erase a working discovery snapshot.
    // A non-empty list can still legitimately filter down to no matching models.
    if listed.data.is_empty() {
        return Err(catalog_error(ErrorCategory::Validation));
    }
    for entry in &listed.data {
        validate_model_id(&entry.id).map_err(|_| catalog_error(ErrorCategory::Validation))?;
    }
    // 推理级别和展示的模型目录使用同一份去重、协议过滤后的快照。
    let mut seen = HashSet::new();
    let mut mismatches = 0usize;
    listed.data.retain(|entry| {
        if !seen.insert(entry.id.clone()) {
            return false;
        }
        if protocol.is_some_and(|protocol| entry.excludes(protocol)) {
            if configured.contains(&entry.id) {
                agent_telemetry::event!(
                    Warn,
                    "keeping a configured model that does not advertise the selected protocol",
                );
                mismatches += 1;
            }
            return false;
        }
        true
    });
    if mismatches > 0 {
        tracing::warn!(
            target: transport::HTTPS_MODEL_REQUEST_TARGET,
            model_count = mismatches,
            protocol = protocol.map(HttpsModelProtocol::profile),
            "error.type" = "configured_model_protocol_mismatch",
            "keeping a configured model that does not advertise the selected protocol"
        );
    }
    Ok(listed)
}

impl ModelList {
    fn models(self, protocol: Option<HttpsModelProtocol>) -> Vec<DiscoveredModel> {
        self.data
            .into_iter()
            .map(|entry| DiscoveredModel {
                id: entry.id,
                thinking_format: if protocol == Some(HttpsModelProtocol::OpenAiChat) {
                    thinking::advertised_format(&entry.supported_parameters)
                } else {
                    None
                },
            })
            .collect()
    }
}

fn catalog_error(category: ErrorCategory) -> io::Error {
    let kind = match category {
        ErrorCategory::Timeout => io::ErrorKind::TimedOut,
        ErrorCategory::PermissionDenied => io::ErrorKind::PermissionDenied,
        ErrorCategory::NotFound => io::ErrorKind::NotFound,
        ErrorCategory::Validation => io::ErrorKind::InvalidData,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(
        kind,
        format!("could not read model gateway catalog ({})", category.code()),
    )
}

fn parse_bearer(bearer: &str) -> io::Result<HeaderValue> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid model bearer credential",
        )
    };
    if bearer.is_empty() || !bearer.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(invalid());
    }
    let mut value = HeaderValue::from_str(&format!("Bearer {bearer}")).map_err(|_| invalid())?;
    value.set_sensitive(true);
    Ok(value)
}

fn validate_model_id(model: &str) -> io::Result<()> {
    if model.trim().is_empty() || model.chars().any(char::is_control) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid model identifier",
        ));
    }
    Ok(())
}

pub(super) fn invalid_gateway_url() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "model gateway base URL must be an absolute HTTPS or explicitly allowed HTTP URL with no user info, query, or fragment",
    )
}

#[cfg(test)]
#[path = "../tests/unit/https/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/unit/https/hooks.rs"]
mod hooks_tests;

#[cfg(test)]
#[path = "../tests/unit/https/reasoning.rs"]
mod reasoning_tests;
