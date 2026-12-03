//! 通过受信任的宿主配置调用固定的 HTTPS 模型端点。

use crate::{
    bearer_header,
    protocol::{
        self, HttpsCodec, HttpsCodecRegistry, HttpsModelProtocol,
        streaming::{SseTimers, UsageMode},
    },
    transport,
};
use bytes::Bytes;
use core_contracts::{
    CallContext, CustomModelGateway, ErrorCategory, KernelModelProvider, KernelModelRequest,
    Modality, ModelAdapter, ModelAdapterIdentity, ModelCapabilities, ModelChunk, ModelChunkStream,
    ModelFailure, ModelFailureDetail, ModelListFuture, ModelReply, TextOperation,
    TextProviderIdentity,
};
use futures_util::{StreamExt, stream};
use http::{HeaderMap, HeaderValue, Request, StatusCode, Uri, header};
use http_body_util::{Full, Limited};
use hyper::body::Incoming;
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    io,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tool_execution_contracts::services::TextToolCatalog;

mod native;

const JSON: &str = "application/json";
const EVENT_STREAM: &str = "text/event-stream";
const MODEL_LIST_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1800);
const ERROR_BODY_TIMEOUT: Duration = Duration::from_millis(100);
const MAX_ERROR_BYTES: usize = 8 * 1024;
pub const HTTPS_MODEL_REQUEST_TARGET: &str = "codeagent_https_model";

type HttpsClient = Client<HttpsConnector<HttpConnector>, Full<Bytes>>;

#[derive(Clone, Copy)]
enum ResponseFormat {
    Json,
    EventStream,
}

impl ResponseFormat {
    fn accept(self) -> &'static str {
        match self {
            Self::Json => JSON,
            Self::EventStream => EVENT_STREAM,
        }
    }
}

#[derive(Clone)]
pub struct HttpsModelProvider {
    client: HttpsClient,
    endpoint: Uri,
    model: String,
    bearer: HeaderValue,
    disable_thinking: bool,
    usage_mode: UsageMode,
    profile: Arc<str>,
    codec: Arc<HttpsCodec>,
    codecs: Option<HttpsCodecRegistry>,
    format: ResponseFormat,
    tools: Arc<[TextOperation]>,
    tool_catalog: Arc<TextToolCatalog>,
}

impl HttpsModelProvider {
    pub fn new(endpoint: &str, model: String, bearer: &str) -> io::Result<Self> {
        let endpoint = parse_endpoint(endpoint)?;
        validate_model_id(&model)?;
        let bearer = parse_bearer(bearer)?;
        Ok(Self {
            client: https_client()?,
            endpoint,
            model,
            bearer,
            disable_thinking: false,
            usage_mode: UsageMode::Strict,
            profile: HttpsModelProtocol::OpenAiChat.profile().into(),
            codec: Arc::new(HttpsCodec::Builtin(HttpsModelProtocol::OpenAiChat)),
            codecs: None,
            format: ResponseFormat::EventStream,
            tools: Arc::new([]),
            tool_catalog: Arc::new(TextToolCatalog::default()),
        })
    }

    /// 仅由宿主为支持此字段的接入启用。不同配置生成不同的 Turn 绑定。
    pub fn with_thinking_disabled(mut self) -> Self {
        self.disable_thinking = true;
        self
    }

    fn encode(
        &self,
        request: &KernelModelRequest<'_>,
        format: ResponseFormat,
    ) -> Result<Bytes, ErrorCategory> {
        self.builtin_protocol()?.encode(
            request,
            protocol::ChatOptions {
                model: &self.model,
                tools: &self.tools,
                streaming: matches!(format, ResponseFormat::EventStream),
                tool_catalog: &self.tool_catalog,
                disable_thinking: self.disable_thinking,
            },
        )
    }

    fn builtin_protocol(&self) -> Result<HttpsModelProtocol, ErrorCategory> {
        match self.codec.as_ref() {
            HttpsCodec::Builtin(protocol) => Ok(*protocol),
            HttpsCodec::Native(_) => Err(ErrorCategory::Internal),
        }
    }

    fn request(
        &self,
        model_request: &KernelModelRequest<'_>,
        format: ResponseFormat,
    ) -> Result<Request<Full<Bytes>>, ErrorCategory> {
        Request::post(self.endpoint.clone())
            .header(header::AUTHORIZATION, self.bearer.clone())
            .header(header::CONTENT_TYPE, JSON)
            .header(header::ACCEPT, format.accept())
            .body(Full::new(self.encode(model_request, format)?))
            .map_err(|_| ErrorCategory::Internal)
    }

    async fn send(
        &self,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
        format: ResponseFormat,
        first_content: Option<tokio::time::Instant>,
    ) -> Result<(Limited<Incoming>, u16), ModelFailure> {
        let response = transport::within_call(context, async {
            let request = self.client.request(self.request(request, format)?);
            let response = match first_content {
                Some(deadline) => tokio::time::timeout_at(deadline, request)
                    .await
                    .map_err(|_| ErrorCategory::Timeout)?,
                None => request.await,
            };
            response.map_err(|error| connection_failure(&error))
        })
        .await?;
        tracing::info!(
            target: HTTPS_MODEL_REQUEST_TARGET,
            turn_id = context.turn_id.as_ref().map(core_contracts::TurnId::as_str),
            model = %self.model,
            endpoint_host = self.endpoint.host(),
            status = response.status().as_u16(),
            streaming = matches!(format, ResponseFormat::EventStream),
            "HTTPS model request returned headers"
        );
        if !response.status().is_success() {
            let status = response.status();
            if let Some(wait) = retry_after(response.headers(), SystemTime::now()) {
                context.report_model_retry_after(wait);
            }
            let detail = if matches!(
                status,
                StatusCode::BAD_REQUEST
                    | StatusCode::UNPROCESSABLE_ENTITY
                    | StatusCode::PAYLOAD_TOO_LARGE
                    | StatusCode::TOO_MANY_REQUESTS
                    | StatusCode::UNAUTHORIZED
                    | StatusCode::FORBIDDEN
                    | StatusCode::SERVICE_UNAVAILABLE
            ) && response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| {
                    let media = value.split(';').next().unwrap_or_default().trim();
                    media.eq_ignore_ascii_case(JSON)
                        || media.eq_ignore_ascii_case("application/problem+json")
                }) {
                transport::within_call(context, async {
                    let body = tokio::time::timeout(
                        ERROR_BODY_TIMEOUT,
                        transport::read_bytes(Limited::new(response.into_body(), MAX_ERROR_BYTES)),
                    )
                    .await
                    .ok()
                    .and_then(Result::ok);
                    Ok::<_, ModelFailure>(body)
                })
                .await
                .map_err(|error| error.with_upstream_status(status.as_u16()))?
            } else {
                None
            };
            return Err(self
                .builtin_protocol()?
                .normalize_http_failure(status, detail.as_deref()));
        }
        let status = response.status().as_u16();
        let body = transport::checked_body(response, format.accept()).map_err(|category| {
            protocol::protocol_failure(category).with_upstream_status(status)
        })?;
        Ok((body, status))
    }

    async fn read_json(
        &self,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
    ) -> Result<ModelReply, ModelFailure> {
        let (response, status) = self
            .send(request, context, ResponseFormat::Json, None)
            .await?;
        let body = transport::within_call(context, transport::read_bytes(response))
            .await
            .map_err(|category| {
                let failure = if category == ErrorCategory::Unavailable {
                    ModelFailure::from_detail(ModelFailureDetail::Truncated)
                } else {
                    ModelFailure::from(category)
                };
                failure.with_upstream_status(status)
            })?;
        self.builtin_protocol()?
            .decode(&body, &self.tools)
            .map_err(|failure| failure.with_upstream_status(status))
    }

    fn provider_identity(&self) -> TextProviderIdentity {
        // HTTP 分帧方式不影响路由身份，既有 Turn 继续匹配原端点、模型和推理设置。
        let mut digest = Sha256::new();
        digest.update(b"codeagent.https-text.config.v1\0");
        digest.update(self.endpoint.to_string().as_bytes());
        digest.update(b"\0");
        digest.update(self.model.as_bytes());
        digest.update([u8::from(self.disable_thinking)]);
        if matches!(self.usage_mode, UsageMode::GatewayFinal) {
            digest.update(b"\0gateway-final-usage");
        }
        if matches!(
            self.codec.as_ref(),
            HttpsCodec::Builtin(HttpsModelProtocol::OpenAiResponses)
        ) {
            digest.update(b"\0openai-responses");
        }
        if self
            .builtin_protocol()
            .map(HttpsModelProtocol::profile)
            .ok()
            != Some(self.profile.as_ref())
        {
            digest.update(b"\0protocol-profile\0");
            digest.update(self.profile.as_bytes());
        }
        if matches!(self.format, ResponseFormat::Json) {
            digest.update(b"\0non-streaming");
        }
        if !self.tools.is_empty() {
            digest.update(b"\0authorized-text-tools\0");
            for operation in self.tools.iter().copied() {
                digest.update(protocol::tool_name(operation).as_bytes());
                digest.update(b"\0");
            }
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
            text: self.tools.is_empty().then(|| identity.clone()),
            approval: Some(identity),
            pins_dispatch_configuration: true,
        }
    }

    fn model_capabilities(&self) -> ModelCapabilities {
        let mut capabilities = ModelCapabilities::default();
        capabilities.input_modalities = Some(vec![Modality::Text]);
        capabilities.output_modalities = Some(vec![Modality::Text]);
        capabilities.protocol = match self.codec.as_ref() {
            HttpsCodec::Builtin(protocol) => protocol.protocol_features(),
            HttpsCodec::Native(codec) => codec.protocol_features(),
        };
        capabilities
    }

    fn protocol_profile(&self) -> Option<&str> {
        Some(&self.profile)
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
        match self.codec.as_ref() {
            HttpsCodec::Builtin(_) => self.encode(request, self.format).map(|_| ()),
            HttpsCodec::Native(codec) => {
                self.native_preflight(codec.as_ref(), request, context, self.format)
            }
        }
    }

    fn stream<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a> {
        let protocol = match self.codec.as_ref() {
            HttpsCodec::Builtin(protocol) => *protocol,
            HttpsCodec::Native(codec) => {
                return self.native_stream(codec.clone(), request, context, self.format);
            }
        };
        if matches!(self.format, ResponseFormat::Json) {
            return Box::pin(
                stream::once(async move {
                    let result = self.read_json(&request, &context).await;
                    [
                        result
                            .as_ref()
                            .ok()
                            .map(protocol::streaming::completed_block),
                        Some(ModelChunk::Finish(result)),
                    ]
                })
                .flat_map(|chunks| stream::iter(chunks.into_iter().flatten())),
            );
        }
        let open = stream::once(async move {
            let timers = SseTimers::start();
            match self
                .send(
                    &request,
                    &context,
                    ResponseFormat::EventStream,
                    Some(timers.first_content),
                )
                .await
            {
                Ok((body, status)) => Box::pin(
                    protocol
                        .chunks(body, &self.tools, context, self.usage_mode, timers)
                        .map(move |chunk| match chunk {
                            ModelChunk::Finish(Err(failure)) => {
                                ModelChunk::Finish(Err(failure.with_upstream_status(status)))
                            }
                            chunk => chunk,
                        }),
                ) as ModelChunkStream<'a>,
                Err(error) => {
                    Box::pin(stream::iter([ModelChunk::Finish(Err(error))])) as ModelChunkStream<'a>
                }
            }
        });
        Box::pin(open.flatten())
    }
}

impl KernelModelProvider for HttpsModelProvider {
    fn preflight(
        &self,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
    ) -> Result<(), ErrorCategory> {
        match self.codec.as_ref() {
            HttpsCodec::Builtin(_) => self.encode(request, ResponseFormat::Json).map(|_| ()),
            HttpsCodec::Native(codec) => {
                self.native_preflight(codec.as_ref(), request, context, ResponseFormat::Json)
            }
        }
    }

    fn text_provider_identity(&self) -> Option<TextProviderIdentity> {
        self.tools.is_empty().then(|| self.provider_identity())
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
        if let HttpsCodec::Native(codec) = self.codec.as_ref() {
            let mut stream = self.native_stream(
                codec.clone(),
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
            return Err(ModelFailure::from_detail(ModelFailureDetail::Truncated));
        }
        self.read_json(&request, &context).await
    }
}

/// 同一个受信任的 HTTPS 网关提供目录和模型调用，绑定同一客户端和凭据。
pub struct HttpsModelGateway {
    client: HttpsClient,
    models_endpoint: Uri,
    model_endpoint: Uri,
    bearer: HeaderValue,
    profile: Arc<str>,
    codec: Arc<HttpsCodec>,
    codecs: HttpsCodecRegistry,
    format: ResponseFormat,
    tools: Arc<[TextOperation]>,
    tool_catalog: Arc<TextToolCatalog>,
}

impl HttpsModelGateway {
    pub fn is_supported_base_url(value: &str) -> bool {
        parse_https_uri(value).is_some()
    }

    pub fn new(base_url: &str, bearer: &str) -> io::Result<Self> {
        Self::with_protocol(base_url, bearer, HttpsModelProtocol::OpenAiChat)
    }

    pub fn with_protocol(
        base_url: &str,
        bearer: &str,
        protocol: HttpsModelProtocol,
    ) -> io::Result<Self> {
        Self::with_profile(
            base_url,
            bearer,
            protocol.profile(),
            HttpsCodecRegistry::builtins(),
        )
    }

    pub fn with_profile(
        base_url: &str,
        bearer: &str,
        profile: &str,
        codecs: &HttpsCodecRegistry,
    ) -> io::Result<Self> {
        let base = parse_https_uri(base_url).ok_or_else(invalid_gateway_url)?;
        let codec = codecs.resolve(profile).ok_or_else(|| {
            io::Error::new(io::ErrorKind::Unsupported, "PROTOCOL_PROFILE_UNREGISTERED")
        })?;
        let path = match codec.as_ref() {
            HttpsCodec::Builtin(protocol) => protocol.path(),
            HttpsCodec::Native(_) => "",
        };
        Ok(Self {
            models_endpoint: gateway_endpoint(&base, "/models")?,
            model_endpoint: gateway_endpoint(&base, path)?,
            bearer: parse_bearer(bearer)?,
            client: https_client()?,
            profile: profile.into(),
            codec,
            codecs: codecs.clone(),
            format: ResponseFormat::EventStream,
            tools: Arc::new([]),
            tool_catalog: Arc::new(TextToolCatalog::default()),
        })
    }

    /// 选择注册后模型适配器实际使用的传输模式。
    pub fn with_streaming(mut self, streaming: bool) -> Self {
        self.format = if streaming {
            ResponseFormat::EventStream
        } else {
            ResponseFormat::Json
        };
        self
    }

    /// 只有受信任宿主可以声明固定操作。工具执行仍走宿主的权限门禁。
    pub fn with_text_tools(
        mut self,
        tools: &[TextOperation],
        catalog: Arc<TextToolCatalog>,
    ) -> Self {
        self.tools = protocol::TOOLS
            .into_iter()
            .filter(|operation| tools.contains(operation))
            .collect();
        self.tool_catalog = catalog;
        self
    }

    pub async fn list_models(&self) -> io::Result<Vec<String>> {
        let body = tokio::time::timeout(MODEL_LIST_TIMEOUT, async {
            let response = self
                .client
                .request(self.list_request()?)
                .await
                .map_err(|_| ErrorCategory::Unavailable)?;
            transport::read_bytes(transport::checked_body(response, JSON)?).await
        })
        .await
        .map_err(|_| catalog_error(ErrorCategory::Timeout))?
        .map_err(catalog_error)?;
        decode_model_list(&body)
    }

    pub fn model(&self, model_id: String) -> io::Result<HttpsModelProvider> {
        validate_model_id(&model_id)?;
        Ok(HttpsModelProvider {
            client: self.client.clone(),
            endpoint: self.model_endpoint.clone(),
            model: model_id,
            bearer: self.bearer.clone(),
            disable_thinking: false,
            usage_mode: UsageMode::GatewayFinal,
            profile: self.profile.clone(),
            codec: self.codec.clone(),
            codecs: Some(self.codecs.clone()),
            format: self.format,
            tools: self.tools.clone(),
            tool_catalog: self.tool_catalog.clone(),
        })
    }

    fn list_request(&self) -> Result<Request<Full<Bytes>>, ErrorCategory> {
        Request::get(self.models_endpoint.clone())
            .header(header::AUTHORIZATION, self.bearer.clone())
            .header(header::ACCEPT, JSON)
            .body(Full::new(Bytes::new()))
            .map_err(|_| ErrorCategory::Internal)
    }
}

impl CustomModelGateway for HttpsModelGateway {
    fn list_models(&self) -> ModelListFuture<'_> {
        Box::pin(HttpsModelGateway::list_models(self))
    }

    fn model_adapter(&self, id: &str) -> io::Result<Arc<dyn ModelAdapter>> {
        Ok(Arc::new(self.model(id.to_owned())?))
    }
}

#[derive(Deserialize)]
struct ModelList {
    data: Vec<ModelEntry>,
}

#[derive(Deserialize)]
struct ModelEntry {
    id: String,
}

fn decode_model_list(body: &[u8]) -> io::Result<Vec<String>> {
    let listed: ModelList =
        serde_json::from_slice(body).map_err(|_| catalog_error(ErrorCategory::Validation))?;
    let mut seen = HashSet::new();
    let mut models = Vec::new();
    for entry in &listed.data {
        validate_model_id(&entry.id).map_err(|_| catalog_error(ErrorCategory::Validation))?;
        if seen.insert(entry.id.as_str()) {
            models.push(entry.id.clone());
        }
    }
    Ok(models)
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

fn https_client() -> io::Result<HttpsClient> {
    let mut tcp = HttpConnector::new();
    tcp.enforce_http(false);
    tcp.set_connect_timeout(Some(CONNECT_TIMEOUT));
    let connector = HttpsConnectorBuilder::new()
        .with_native_roots()
        .map_err(|_| io::Error::other("could not load TLS root certificates"))?
        .https_only()
        .enable_http1()
        .wrap_connector(tcp);
    Ok(Client::builder(TokioExecutor::new())
        .retry_canceled_requests(false)
        .build(connector))
}

fn connection_failure(error: &(dyn std::error::Error + 'static)) -> ModelFailure {
    let mut cause = Some(error);
    while let Some(error) = cause {
        if error
            .downcast_ref::<io::Error>()
            .is_some_and(|error| error.kind() == io::ErrorKind::TimedOut)
        {
            return ErrorCategory::Timeout.into();
        }
        cause = error.source();
    }
    ModelFailure::from_detail(ModelFailureDetail::Network)
}

fn retry_after(headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    let mut values = headers.get_all(header::RETRY_AFTER).iter();
    let value = values.next()?.to_str().ok()?.trim();
    if values.next().is_some() {
        return None;
    }
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return value.parse().ok().map(Duration::from_secs);
    }
    httpdate::parse_http_date(value)
        .ok()
        .map(|time| time.duration_since(now).unwrap_or_default())
}

fn parse_bearer(bearer: &str) -> io::Result<HeaderValue> {
    bearer_header(bearer).map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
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

fn invalid_gateway_url() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "model gateway base URL must be an absolute HTTPS URL with no user info or query",
    )
}

fn gateway_endpoint(base: &Uri, suffix: &str) -> io::Result<Uri> {
    let path = format!("{}{suffix}", base.path().trim_end_matches('/'));
    let mut parts = base.clone().into_parts();
    parts.path_and_query = Some(path.parse().map_err(|_| invalid_gateway_url())?);
    Uri::from_parts(parts).map_err(|_| invalid_gateway_url())
}

fn parse_endpoint(endpoint: &str) -> io::Result<Uri> {
    parse_https_uri(endpoint)
        .filter(|uri| uri.path() != "/")
        .ok_or_else(|| io::Error::new(
            io::ErrorKind::InvalidInput,
            "model endpoint must be an absolute HTTPS URL with a path and no user info or query",
        ))
}

fn parse_https_uri(endpoint: &str) -> Option<Uri> {
    let uri: Uri = endpoint.parse().ok()?;
    if uri.scheme() != Some(&http::uri::Scheme::HTTPS)
        || uri
            .authority()
            .is_none_or(|value| value.as_str().contains('@') || value.host().is_empty())
        || uri.port_u16() == Some(0)
        || uri.query().is_some()
        || endpoint.contains('#')
    {
        return None;
    }
    Some(uri)
}

#[cfg(test)]
#[path = "../tests/unit/https/tests.rs"]
mod tests;
