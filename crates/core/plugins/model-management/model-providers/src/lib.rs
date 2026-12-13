//! 对接宿主显式配置的回环与 HTTPS 文本模型。

mod plugin;
pub use plugin::{
    LoopbackModelPlugin, LoopbackModelProbe, LoopbackModelService, ModelProviderService,
};

use core_contracts::{CallContext, ErrorCategory};
use core_contracts::{
    KernelMessage, KernelModelProvider, KernelModelRequest, ModelChunk, ModelChunkStream,
    ModelFailure, ModelReply, TextOperation, TextProviderIdentity,
};
use futures_util::StreamExt;
use http::HeaderValue;
use sha2::{Digest, Sha256};
use std::{
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};
use thiserror::Error;
use tool_execution_contracts::services::TextToolCatalog;

use agent_codec_openai_chat as protocol;
use agent_model_inference_support::RequestBodyDebug;
mod transport;
pub mod worker_model_wire;

const PROVIDER_ID: &str = "codeagent.provider.loopback-text";

#[derive(Debug, Error, Eq, PartialEq)]
pub enum ProviderConfigError {
    #[error("model address must be a loopback IP with a nonzero port")]
    InvalidAddress,
    #[error("model identifier cannot be blank")]
    InvalidModel,
    #[error("invalid model bearer credential")]
    InvalidCredential,
}

/// 仅发送文本消息到固定的本机 Chat Completions 接口。
#[derive(Clone)]
pub struct LoopbackModelProvider {
    address: SocketAddr,
    model: String,
    bearer: Option<HeaderValue>,
    credentials: Option<Arc<dyn ModelCredentialResolver>>,
    tools: Vec<TextOperation>,
    tool_catalog: Arc<TextToolCatalog>,
    tool_fingerprint: Option<[u8; 32]>,
    force_dispatch_pin: bool,
    streaming: bool,
}

pub use core_contracts::{ModelBearerLookup, ModelCredentialResolver};

impl LoopbackModelProvider {
    pub fn new(
        address: SocketAddr,
        model: impl Into<String>,
        bearer: Option<&str>,
    ) -> Result<Self, ProviderConfigError> {
        if !address.ip().is_loopback() || address.port() == 0 {
            return Err(ProviderConfigError::InvalidAddress);
        }
        let model = model.into();
        if model.trim().is_empty() {
            return Err(ProviderConfigError::InvalidModel);
        }
        let bearer = bearer.map(bearer_header).transpose()?;
        Ok(Self {
            address,
            model,
            bearer,
            credentials: None,
            tools: Vec::new(),
            tool_catalog: Arc::new(TextToolCatalog::default()),
            tool_fingerprint: None,
            force_dispatch_pin: false,
            streaming: false,
        })
    }

    pub fn has_static_bearer(&self) -> bool {
        self.bearer.is_some()
    }

    pub fn with_credential_resolver(mut self, resolver: Arc<dyn ModelCredentialResolver>) -> Self {
        self.credentials = Some(resolver);
        self
    }

    /// 作用域只随部署端点或模型变化，在线工具升级和凭据轮换不改变作用域。
    pub fn credential_scope(&self) -> [u8; 32] {
        let mut digest = Sha256::new();
        digest.update(b"codeagent.loopback-model-credential.scope.v1\0");
        digest.update(self.address.to_string().as_bytes());
        digest.update(b"\0");
        digest.update(self.model.as_bytes());
        digest.finalize().into()
    }

    /// 验证候选凭据能调用固定模型。只发送合成消息，不附加工具或任何 Turn 内容。
    async fn probe_bearer(&self, bearer: &HeaderValue) -> Result<(), ErrorCategory> {
        self.probe_with_bearer(Some(bearer)).await
    }

    /// 本机健康检查可使用宿主解析的活动凭据、配置的静态值或匿名连接。
    async fn probe_health(&self, active_bearer: Option<&HeaderValue>) -> Result<(), ErrorCategory> {
        self.probe_with_bearer(active_bearer.or(self.bearer.as_ref()))
            .await
    }

    async fn probe_with_bearer(&self, bearer: Option<&HeaderValue>) -> Result<(), ErrorCategory> {
        let messages = [KernelMessage::User("OK".into())];
        let request = KernelModelRequest {
            messages: &messages,
            remaining_tokens: 1,
            remaining_cost_micros: 0,
        };
        let payload = protocol::encode(
            &request,
            protocol::ChatOptions {
                model: &self.model,
                tools: &[],
                streaming: self.streaming,
                tool_catalog: &self.tool_catalog,
                controls: protocol::ModelControls::default(),
            },
        )?;
        let result = if self.streaming {
            let context = CallContext::new(
                "model-probe".into(),
                "model-probe".into(),
                Instant::now() + Duration::from_secs(5),
                "local-service".into(),
            );
            collect_reply(
                transport::stream(
                    self.address,
                    bearer,
                    payload,
                    &[],
                    &context,
                    RequestBodyDebug::default(),
                ),
                &context,
            )
            .await
        } else {
            let response = tokio::time::timeout(
                Duration::from_secs(5),
                transport::complete(self.address, bearer, payload, RequestBodyDebug::default()),
            )
            .await
            .map_err(|_| ErrorCategory::Timeout)??;
            protocol::decode(&response, &[])
        };
        match result {
            Ok(_) => Ok(()),
            // 探测限制为一个 Token，协议有效且已核算使用量的截断也证明凭据有效。
            Err(failure)
                if failure.category == ErrorCategory::ResourceExhausted
                    && failure.usage.is_some() =>
            {
                Ok(())
            }
            Err(failure) => Err(failure.category),
        }
    }

    /// 由服务端注入运行时发布的统一描述。各 Turn 仍由自己的路由选择启用哪些操作。
    pub fn with_tool_catalog(mut self, catalog: Arc<TextToolCatalog>) -> Self {
        self.tool_catalog = catalog;
        self
    }

    /// 按已选路由声明固定工具。调用使用独立的权限校验与审批。
    pub fn with_text_tools(mut self, tools: Vec<TextOperation>) -> Self {
        self.tools = tool_execution_contracts::services::TEXT_OPERATIONS
            .into_iter()
            .filter(|tool| tools.contains(tool) || self.tools.contains(tool))
            .collect();
        self
    }

    pub fn with_artifact_tool(self) -> Self {
        self.with_text_tools(vec![TextOperation::SaveArtifact])
    }

    /// 启动器显式启用 Chat Completions SSE。未启用的连接继续使用原 JSON 协议。
    pub fn with_streaming(mut self) -> Self {
        self.streaming = true;
        self
    }

    /// 在线操作由每个 Turn 的快照声明，停用时从模型工具目录移除。
    pub fn without_text_tool(mut self, operation: TextOperation) -> Self {
        self.tools.retain(|tool| *tool != operation);
        self
    }

    /// 将已验签的外部工具配置加入模型装配标识。
    pub fn with_tool_fingerprint(mut self, digest: [u8; 32]) -> Self {
        self.tool_fingerprint = Some(digest);
        self
    }

    /// 在线路由需要持久固定包含停用状态在内的装配身份。
    pub fn with_dispatch_fingerprint(mut self, digest: Option<[u8; 32]>) -> Self {
        self.tool_fingerprint = digest;
        self.force_dispatch_pin = true;
        self
    }

    fn identity(&self) -> TextProviderIdentity {
        // 令牌轮换不改变模型版本固定，也不把令牌纳入持久摘要。
        let mut digest = Sha256::new();
        let tool_mode = !self.tools.is_empty() || self.tool_fingerprint.is_some();
        let domain: &[u8] = match (tool_mode, self.streaming) {
            (false, false) => b"codeagent.loopback-text.config.v1\0",
            (true, false) => b"codeagent.loopback-tools.config.v1\0",
            (false, true) => b"codeagent.loopback-stream-text.config.v1\0",
            (true, true) => b"codeagent.loopback-stream-tools.config.v1\0",
        };
        digest.update(domain);
        digest.update(self.address.to_string().as_bytes());
        digest.update(b"\0");
        if tool_mode {
            digest.update((self.model.len() as u64).to_le_bytes());
        }
        digest.update(self.model.as_bytes());
        if tool_mode {
            // 序列化配置标记与模型名分开，工具集变化后旧审批不能被复用。
            digest.update([self.tools.len() as u8]);
            for operation in &self.tools {
                digest.update(
                    tool_execution_contracts::services::text_tool_name(*operation).as_bytes(),
                );
                digest.update(b"\0");
            }
            if let Some(fingerprint) = self.tool_fingerprint {
                digest.update(fingerprint);
            }
        }
        TextProviderIdentity {
            plugin_id: PROVIDER_ID.into(),
            plugin_version: env!("CARGO_PKG_VERSION").into(),
            config_digest: digest.finalize().into(),
        }
    }

    /// 使用当前 Turn 的凭据发送回环请求，将 SSE 或 JSON 结果统一成内核分片。
    fn stream_chunks<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a> {
        Box::pin(async_stream::stream! {
            let debug = RequestBodyDebug::capture(transport::CHAT_PATH, self.tools.iter().map(|op| {
                (self.tool_catalog.definition(*op).name, false)
            }));
            let target = transport::within_call(&context, async {
                let payload = protocol::encode(
                    &request,
                    protocol::ChatOptions {
                        model: &self.model,
                        tools: &self.tools,
                        streaming: self.streaming,
                        tool_catalog: &self.tool_catalog,
                        controls: protocol::ModelControls::default(),
                    },
                )?;
                let bearer = self.request_bearer(&context).await?;
                Ok::<_, ErrorCategory>((payload, bearer))
            }).await;
            let (payload, bearer) = match target {
                Ok(target) => target,
                Err(error) => {
                    yield ModelChunk::Finish(Err(error.into()));
                    return;
                }
            };
            if self.streaming {
                let mut chunks = transport::stream(self.address, bearer.as_ref(), payload, &self.tools, &context, debug);
                while let Some(chunk) = chunks.next().await {
                    yield chunk;
                }
            } else {
                let result = transport::within_call(&context, transport::complete(self.address, bearer.as_ref(), payload, debug))
                    .await.map_err(ModelFailure::from).and_then(|body| protocol::decode(&body, &self.tools));
                if let Ok(reply) = &result {
                    yield agent_model_inference_support::completed_block(reply);
                }
                yield ModelChunk::Finish(result);
            }
        })
    }

    /// 有版本化凭据解析器时读取本轮固定的 Bearer，否则使用启动时配置的静态凭据。
    async fn request_bearer(
        &self,
        context: &CallContext,
    ) -> Result<Option<HeaderValue>, ErrorCategory> {
        let Some(resolver) = &self.credentials else {
            return Ok(self.bearer.clone());
        };
        let turn = context.turn_id.clone().ok_or(ErrorCategory::Conflict)?;
        resolver
            .bearer(turn)
            .await?
            .map(|value| {
                let mut header =
                    HeaderValue::from_str(value.expose()).map_err(|_| ErrorCategory::Validation)?;
                header.set_sensitive(true);
                Ok(header)
            })
            .transpose()
    }
}

impl KernelModelProvider for LoopbackModelProvider {
    fn text_provider_identity(&self) -> Option<TextProviderIdentity> {
        self.tools.is_empty().then(|| self.identity())
    }

    fn approval_provider_identity(&self) -> Option<TextProviderIdentity> {
        Some(self.identity())
    }

    fn pins_dispatch_configuration(&self) -> bool {
        self.force_dispatch_pin || self.tool_fingerprint.is_some() || self.streaming
    }

    async fn complete(
        &self,
        request: KernelModelRequest<'_>,
        context: CallContext,
    ) -> Result<ModelReply, ModelFailure> {
        collect_reply(self.stream_chunks(request, context.clone()), &context).await
    }
}

/// 聚合内核流到唯一终态，同时逐段转发正文供已有的预览消费者使用。
async fn collect_reply(
    mut chunks: ModelChunkStream<'_>,
    context: &CallContext,
) -> Result<ModelReply, ModelFailure> {
    while let Some(chunk) = chunks.next().await {
        match chunk {
            ModelChunk::TextDelta { text, .. } => context.emit_token(&text),
            ModelChunk::Finish(result) => return result,
            _ => {}
        }
    }
    Err(ModelFailure::from_detail(
        core_contracts::ModelFailureDetail::Truncated,
    ))
}

pub fn bearer_header(token: &str) -> Result<HeaderValue, ProviderConfigError> {
    if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(ProviderConfigError::InvalidCredential);
    }
    let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| ProviderConfigError::InvalidCredential)?;
    // 认证信息不加入 Provider 调试输出，HeaderValue 也标为敏感。
    value.set_sensitive(true);
    Ok(value)
}

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
