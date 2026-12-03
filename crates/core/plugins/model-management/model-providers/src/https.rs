//! 通过受信任的宿主配置调用固定的 HTTPS Chat Completions 端点。

use crate::{bearer_header, protocol, protocol::streaming::UsageMode, transport};
use bytes::Bytes;
use core_contracts::{
    CallContext, CustomModelGateway, ErrorCategory, KernelModelProvider, KernelModelRequest,
    ModelAdapter, ModelAdapterIdentity, ModelChunk, ModelChunkStream, ModelFailure,
    ModelListFuture, ModelReply, TextProviderIdentity,
};
use futures_util::{StreamExt, stream};
use http::{HeaderValue, Request, Uri, header};
use http_body_util::{Full, Limited};
use hyper::body::Incoming;
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{collections::HashSet, io, sync::Arc, time::Duration};
use tool_execution_contracts::services::TextToolCatalog;

const JSON: &str = "application/json";
const EVENT_STREAM: &str = "text/event-stream";
const MODEL_LIST_TIMEOUT: Duration = Duration::from_secs(15);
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
        protocol::encode(
            request,
            protocol::ChatOptions {
                model: &self.model,
                tools: &[],
                streaming: matches!(format, ResponseFormat::EventStream),
                tool_catalog: &TextToolCatalog::default(),
                disable_thinking: self.disable_thinking,
            },
        )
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
    ) -> Result<Limited<Incoming>, ErrorCategory> {
        let response = self
            .client
            .request(self.request(request, format)?)
            .await
            .map_err(|_| ErrorCategory::Unavailable)?;
        tracing::info!(
            target: HTTPS_MODEL_REQUEST_TARGET,
            turn_id = context.turn_id.as_ref().map(core_contracts::TurnId::as_str),
            model = %self.model,
            endpoint_host = self.endpoint.host(),
            status = response.status().as_u16(),
            streaming = matches!(format, ResponseFormat::EventStream),
            "HTTPS model request returned headers"
        );
        transport::checked_body(response, format.accept())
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

    fn preflight(
        &self,
        request: &KernelModelRequest<'_>,
        _context: &CallContext,
    ) -> Result<(), ErrorCategory> {
        self.encode(request, ResponseFormat::EventStream)
            .map(|_| ())
    }

    fn stream<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a> {
        let open = stream::once(async move {
            match transport::within_call(
                &context,
                self.send(&request, &context, ResponseFormat::EventStream),
            )
            .await
            {
                Ok(body) => protocol::streaming::chunks(body, &[], context, self.usage_mode),
                Err(error) => Box::pin(stream::iter([ModelChunk::Finish(Err(error.into()))]))
                    as ModelChunkStream<'a>,
            }
        });
        Box::pin(open.flatten())
    }
}

impl KernelModelProvider for HttpsModelProvider {
    fn preflight(
        &self,
        request: &KernelModelRequest<'_>,
        _context: &CallContext,
    ) -> Result<(), ErrorCategory> {
        self.encode(request, ResponseFormat::Json).map(|_| ())
    }

    fn text_provider_identity(&self) -> Option<TextProviderIdentity> {
        Some(self.provider_identity())
    }

    fn pins_dispatch_configuration(&self) -> bool {
        true
    }

    async fn complete(
        &self,
        request: KernelModelRequest<'_>,
        context: CallContext,
    ) -> Result<ModelReply, ErrorCategory> {
        self.complete_measured(request, context)
            .await
            .map_err(|failure| failure.category)
    }

    async fn complete_measured(
        &self,
        request: KernelModelRequest<'_>,
        context: CallContext,
    ) -> Result<ModelReply, ModelFailure> {
        transport::within_call(&context, async {
            let response = self.send(&request, &context, ResponseFormat::Json).await?;
            let body = transport::read_bytes(response).await?;
            Ok(protocol::decode(&body, &[]))
        })
        .await?
    }
}

/// 同一个受信任的 HTTPS 网关提供目录和模型调用，绑定同一客户端和凭据。
pub struct HttpsModelGateway {
    client: HttpsClient,
    models_endpoint: Uri,
    chat_endpoint: Uri,
    bearer: HeaderValue,
}

impl HttpsModelGateway {
    pub fn new(base_url: &str, bearer: &str) -> io::Result<Self> {
        let base = parse_https_uri(base_url).ok_or_else(invalid_gateway_url)?;
        Ok(Self {
            models_endpoint: gateway_endpoint(&base, "/models")?,
            chat_endpoint: gateway_endpoint(&base, "/chat/completions")?,
            bearer: parse_bearer(bearer)?,
            client: https_client()?,
        })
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
            endpoint: self.chat_endpoint.clone(),
            model: model_id,
            bearer: self.bearer.clone(),
            disable_thinking: false,
            usage_mode: UsageMode::GatewayFinal,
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
    let connector = HttpsConnectorBuilder::new()
        .with_native_roots()
        .map_err(|_| io::Error::other("could not load TLS root certificates"))?
        .https_only()
        .enable_http1()
        .build();
    Ok(Client::builder(TokioExecutor::new())
        .retry_canceled_requests(false)
        .build(connector))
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
