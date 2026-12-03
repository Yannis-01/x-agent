//! 内核与本进程 Provider、纯文本能力门禁之间的调用契约。

use crate::{ApprovalId, CallContext, ErrorCategory};
use std::{borrow::Cow, collections::BTreeSet, fmt, future::Future, pin::Pin, sync::Arc};

/// 接入标识和上游模型标识共同确定一条模型路由。
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRef {
    pub provider_id: String,
    pub model_id: String,
}

/// 由宿主认证并从持久会话或工作区派生的模型路由作用域。
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ModelRouteScope {
    pub owner_id: String,
    pub workspace_id: Option<String>,
}

impl ModelRouteScope {
    pub fn new(owner_id: impl Into<String>, workspace_id: Option<String>) -> Self {
        Self {
            owner_id: owner_id.into(),
            workspace_id,
        }
    }
}

/// 目录中的可公开接入信息，由实际注册的模型路由生成。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelProviderInfo {
    pub id: String,
    pub name: String,
    pub models: Vec<String>,
    pub default_model: String,
}

/// 发送给模型的规范化消息。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub enum KernelMessage {
    System(String),
    User(String),
    Assistant(String),
    /// 检索得到的引用资料，Provider 必须按非特权内容发送。
    RetrievedContext(String),
    ToolCall(TextToolCall),
    ToolResult {
        call_id: String,
        feedback: TextToolFeedback,
    },
}

impl KernelMessage {
    /// 文本及单条消息开销使用的上下文字节数。
    pub fn text_size(&self) -> usize {
        let size = match self {
            Self::System(text)
            | Self::User(text)
            | Self::Assistant(text)
            | Self::RetrievedContext(text) => text.len(),
            Self::ToolCall(call) => call.call_id.len().saturating_add(call.text.len()),
            Self::ToolResult { call_id, feedback } => match feedback {
                TextToolFeedback::Completed(text) => call_id.len().saturating_add(text.len()),
                TextToolFeedback::Denied => call_id.len(),
            },
        };
        // 每条消息至少消耗一个单位，空文本也受上下文总量限制。
        size.saturating_add(1)
    }
}

/// 内核只接收明确定义的文本操作，写入由应用层审批与账本门禁控制。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum TextOperation {
    Uppercase,
    CountCharacters,
    SaveArtifact,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextToolCall {
    pub call_id: String,
    pub operation: TextOperation,
    pub text: String,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum TextToolFeedback {
    Completed(String),
    Denied,
}

#[derive(Debug)]
pub enum TextToolOutcome {
    Completed(String),
    Denied,
    ApprovalRequired(ApprovalId),
}

/// 可信门禁为待审批的具体调用返回授权绑定。客户端只提交决定。
pub struct ApprovalCapability {
    pub plugin_id: String,
    pub plugin_version: String,
    pub capability: String,
    pub action: String,
    pub parameter_digest: String,
    pub permissions: BTreeSet<String>,
    pub risk: ApprovalRisk,
    pub policy_version: String,
}

pub enum ApprovalRisk {
    High,
    Critical,
}

/// Provider 使用预算余量限制本次请求，返回实测用量。
#[derive(Debug)]
pub struct KernelModelRequest<'a> {
    pub messages: &'a [KernelMessage],
    pub remaining_tokens: u64,
    pub remaining_cost_micros: u64,
}

#[derive(Debug)]
pub enum ModelAction {
    Final(String),
    TextTool(TextToolCall),
}

#[derive(Debug)]
pub struct ModelReply {
    pub action: ModelAction,
    pub usage: ModelUsage,
}

/// 归一后的调用失败，可携带上游实际状态与校验后的用量。
#[derive(Debug)]
pub struct ModelFailure {
    pub category: ErrorCategory,
    pub usage: Option<ModelUsage>,
    detail: Option<ModelFailureDetail>,
    upstream_status: Option<u16>,
}

impl From<ErrorCategory> for ModelFailure {
    fn from(category: ErrorCategory) -> Self {
        Self {
            category,
            usage: None,
            detail: None,
            upstream_status: None,
        }
    }
}

/// 模型域独有的失败语义。内核继续用既有 ErrorCategory 对失败分流。
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelFailureDetail {
    AuthExpired,
    ContextWindowExceeded,
    Network,
    OutputLimitExceedsWindow,
    Overloaded,
    PolicyDenied,
    Protocol,
    QuotaExhausted,
    RequestPayloadTooLarge,
    Truncated,
    Unknown,
}

impl ModelFailureDetail {
    fn category(self) -> ErrorCategory {
        match self {
            Self::AuthExpired | Self::PolicyDenied => ErrorCategory::PermissionDenied,
            Self::ContextWindowExceeded | Self::QuotaExhausted | Self::RequestPayloadTooLarge => {
                ErrorCategory::ResourceExhausted
            }
            Self::OutputLimitExceedsWindow | Self::Protocol => ErrorCategory::Validation,
            Self::Network | Self::Overloaded | Self::Truncated => ErrorCategory::Unavailable,
            Self::Unknown => ErrorCategory::Internal,
        }
    }

    fn public_code(self) -> &'static str {
        match self {
            Self::AuthExpired => "auth_expired",
            Self::ContextWindowExceeded => "context_window_exceeded",
            Self::Network => "network",
            Self::OutputLimitExceedsWindow => "output_limit_exceeds_window",
            Self::Overloaded => "overloaded",
            Self::PolicyDenied => "policy_denied",
            Self::Protocol => "protocol",
            Self::QuotaExhausted => "quota_exhausted",
            Self::RequestPayloadTooLarge => "request_payload_too_large",
            Self::Truncated => "truncated",
            Self::Unknown => "unknown",
        }
    }
}

/// 对外失败可以直接序列化，内容只来自已登记的语义和实际 HTTP 状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct PublicModelError {
    pub code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    pub message: &'static str,
}

impl ModelFailure {
    pub fn from_detail(detail: ModelFailureDetail) -> Self {
        Self {
            detail: Some(detail),
            ..Self::from(detail.category())
        }
    }

    pub fn detail(&self) -> Option<ModelFailureDetail> {
        self.detail
            .filter(|detail| detail.category() == self.category)
    }

    pub fn with_usage(mut self, usage: Option<ModelUsage>) -> Self {
        self.usage = usage;
        self
    }

    pub fn with_upstream_status(mut self, status: u16) -> Self {
        self.upstream_status = Some(status);
        self
    }

    pub fn upstream_status(&self) -> Option<u16> {
        self.upstream_status
    }

    pub fn public_code(&self) -> &'static str {
        self.detail().map_or_else(
            || match self.category {
                ErrorCategory::Validation
                | ErrorCategory::PermissionDenied
                | ErrorCategory::Timeout
                | ErrorCategory::Cancelled
                | ErrorCategory::Unavailable
                | ErrorCategory::NotFound
                | ErrorCategory::RateLimited
                | ErrorCategory::QueueFull
                | ErrorCategory::ResourceExhausted => self.category.code(),
                _ => "unknown",
            },
            ModelFailureDetail::public_code,
        )
    }

    /// 历史宿主需要数字映射时的建议值，独立于上游实际状态。
    pub fn public_http_status(&self) -> u16 {
        match self.detail() {
            Some(ModelFailureDetail::AuthExpired) => 401,
            Some(
                ModelFailureDetail::ContextWindowExceeded
                | ModelFailureDetail::RequestPayloadTooLarge,
            ) => 413,
            Some(
                ModelFailureDetail::Network
                | ModelFailureDetail::Protocol
                | ModelFailureDetail::Truncated,
            ) => 502,
            Some(ModelFailureDetail::Unknown) => 500,
            _ if self.public_code() == "unknown" => 500,
            _ => self.category.default_status(),
        }
    }

    pub fn to_public_error(&self) -> PublicModelError {
        let code = self.public_code();
        let message = match code {
            "validation" => "模型请求参数无效",
            "policy_denied" => "模型调用被策略拒绝",
            "permission_denied" => "模型服务拒绝访问",
            "auth_expired" => "模型凭据已失效",
            "timeout" => "模型调用超时",
            "cancelled" => "模型调用已取消",
            "unavailable" => "模型服务暂不可用",
            "not_found" => "模型或端点不存在",
            "rate_limited" => "请求过于频繁",
            "queue_full" => "模型服务队列已满",
            "quota_exhausted" => "模型配额已用尽",
            "context_window_exceeded" => "模型上下文超限",
            "output_limit_exceeds_window" => "模型输出上限超过剩余上下文",
            "request_payload_too_large" => "请求体过大",
            "resource_exhausted" => "模型资源上限已达到",
            "network" => "连接模型服务失败",
            "overloaded" => "模型服务暂时过载",
            "truncated" => "模型响应流提前结束",
            "protocol" => "模型响应不符合协议",
            _ => "模型调用失败",
        };
        PublicModelError {
            code,
            status: self.upstream_status,
            message,
        }
    }
}

/// 上游消息头，供调用方关联增量、完整块和旧协议投影。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelStreamHeader {
    pub message_id: Option<String>,
    pub model_id: Option<String>,
}

/// 通过适配器验证并完成组装的内容，可安全地交付给调用方。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ModelContentBlock {
    Text {
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
}

/// 完整块使用与增量一致的索引。每次调用仍以一个成功或失败终态收尾。
#[derive(Debug)]
pub enum ModelChunk {
    BlockStart(ModelStreamHeader),
    TextDelta {
        block_index: u32,
        text: String,
    },
    BlockCompleted {
        block_index: u32,
        block: ModelContentBlock,
        /// Set when the producer has already validated the terminal usage.
        validated_usage: Option<ModelUsage>,
    },
    Finish(Result<ModelReply, ModelFailure>),
}

pub type ModelChunkStream<'a> = Pin<Box<dyn futures_core::Stream<Item = ModelChunk> + Send + 'a>>;

/// 宿主负责将兼容载荷包装成旧 SDK 消息，并补充会话等元数据。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LegacyModelEvent {
    StreamEvent {
        event: serde_json::Value,
    },
    Assistant {
        message: serde_json::Value,
        error: Option<String>,
    },
}

pub trait LegacyModelEventSink: Send + Sync {
    /// 按调用顺序接收一批事件。批次中的事件按给出的顺序发布。
    fn publish_batch(
        &self,
        events: Vec<LegacyModelEvent>,
    ) -> Pin<Box<dyn Future<Output = Result<(), ModelFailure>> + Send + '_>>;
}

/// 进程内模型调用元数据，无需编码进上游请求。
#[derive(Clone, Default)]
pub struct CallMetadata {
    pub legacy_event_sink: Option<Arc<dyn LegacyModelEventSink>>,
}

impl fmt::Debug for CallMetadata {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CallMetadata")
            .field(
                "legacy_event_sink_configured",
                &self.legacy_event_sink.is_some(),
            )
            .finish()
    }
}

/// 可存入 Turn 绑定的稳定身份。代次由运行时管理，与配置指纹分离。
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ModelAdapterIdentity {
    pub text: Option<TextProviderIdentity>,
    pub approval: Option<TextProviderIdentity>,
    pub pins_dispatch_configuration: bool,
}

/// 统一模型出站契约。每个实例对应一条模型路由，调用应遵守上下文的取消和时限。
pub trait ModelAdapter: Send + Sync + 'static {
    fn identity(&self) -> ModelAdapterIdentity {
        ModelAdapterIdentity::default()
    }

    /// Internal equality token for deciding whether a published adapter can be reused.
    /// This token is never persisted or emitted to telemetry.
    fn publication_revision(&self) -> Option<[u8; 32]> {
        None
    }

    /// Settings 槽位由接入在注册时附加，供社区旁路调用选模。
    fn model_roles(&self) -> &[crate::ModelRole] {
        &[]
    }

    fn is_active(&self) -> bool {
        true
    }

    fn preflight(
        &self,
        _request: &KernelModelRequest<'_>,
        _context: &CallContext,
    ) -> Result<(), ErrorCategory> {
        Ok(())
    }

    fn stream<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a>;

    /// 沿用旧 Provider 的 `complete` 行为。新适配器可以共用规范化流。
    fn stream_unmeasured<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a> {
        self.stream(request, context)
    }
}

/// 已完成流事件合并和用量规范化的模型适配器。
pub trait KernelModelProvider: Send + Sync {
    /// 本地校验本次编码和参数，必须在记录派发开始事实前完成。
    fn preflight(
        &self,
        _request: &KernelModelRequest<'_>,
        _context: &CallContext,
    ) -> Result<(), ErrorCategory> {
        Ok(())
    }

    /// 受信任宿主装配的固定只读文本 Provider 提供此标记，调用进入观察账本。
    fn text_provider_identity(&self) -> Option<TextProviderIdentity> {
        None
    }

    /// 持久审批续跑重新核对同一 Provider 配置，工具模式可独立提供此标记。
    fn approval_provider_identity(&self) -> Option<TextProviderIdentity> {
        self.text_provider_identity()
    }

    /// 动态工具装配在首次派发前固定。每次调用仍由应用复核已写入的绑定。
    fn pins_dispatch_configuration(&self) -> bool {
        false
    }

    fn complete(
        &self,
        request: KernelModelRequest<'_>,
        context: CallContext,
    ) -> impl Future<Output = Result<ModelReply, ErrorCategory>> + Send;

    /// 兼容原 Provider。缺少可信回执的失败保留待结算状态。
    fn complete_measured(
        &self,
        request: KernelModelRequest<'_>,
        context: CallContext,
    ) -> impl Future<Output = Result<ModelReply, ModelFailure>> + Send {
        async move { self.complete(request, context).await.map_err(Into::into) }
    }
}

/// 应用层门禁负责验证调用、审批状态与权限，并执行固定文本能力。
pub trait KernelTextGateway: Send + Sync {
    /// 应用层用执行版本和扣减后的预算提交派发意图；旧的纯文本门禁沿用原入口。
    fn invoke_for_turn(
        &self,
        call: &TextToolCall,
        approval: Option<&ApprovalId>,
        context: CallContext,
        _turn_version: i64,
        _budget: crate::Budget,
    ) -> impl Future<Output = Result<TextToolOutcome, ErrorCategory>> + Send {
        self.invoke(call, approval, context)
    }

    /// 当前门禁为暂停和恢复返回相同的授权元数据。缺省保留进程内审批路径。
    fn approval_capability(
        &self,
        _call: &TextToolCall,
        _context: &CallContext,
    ) -> Option<ApprovalCapability> {
        None
    }

    fn invoke(
        &self,
        call: &TextToolCall,
        approval: Option<&ApprovalId>,
        context: CallContext,
    ) -> impl Future<Output = Result<TextToolOutcome, ErrorCategory>> + Send;
}

/// Provider 上报的单次调用用量。缓存命中数为输入 Token 的子集。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ModelUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    pub cost_micros: u64,
}

/// 可信宿主装配的 Provider 实现版本与非凭据配置摘要。
#[derive(Clone, PartialEq, Eq)]
pub struct TextProviderIdentity {
    pub plugin_id: Cow<'static, str>,
    pub plugin_version: Cow<'static, str>,
    pub config_digest: [u8; 32],
}

pub type ModelBearerLookup<'a> =
    Pin<Box<dyn Future<Output = Result<Option<ModelBearer>, ErrorCategory>> + Send + 'a>>;

/// 服务端按 Turn 的持久选版解析短期调用使用的实际凭据。
pub trait ModelCredentialResolver: Send + Sync {
    fn bearer(&self, turn: crate::TurnId) -> ModelBearerLookup<'_>;
}

/// 仅在 HTTP 边界显式暴露；调试输出不包含凭据，释放时清除临时副本。
#[derive(Eq, PartialEq)]
pub struct ModelBearer(zeroize::Zeroizing<String>);
impl ModelBearer {
    pub fn new(value: String) -> Self {
        Self(zeroize::Zeroizing::new(value))
    }
    pub fn from_secret(value: zeroize::Zeroizing<String>) -> Self {
        Self(value)
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}
impl std::fmt::Debug for ModelBearer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ModelBearer([REDACTED])")
    }
}
