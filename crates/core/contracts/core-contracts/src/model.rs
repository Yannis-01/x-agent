//! 内核与本进程 Provider、纯文本能力门禁之间的调用契约。

use crate::{ApprovalId, CallContext, ErrorCategory};
use std::{collections::BTreeSet, future::Future};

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

/// 模型明确结束但无法产生动作时，可以携带校验后的实测用量。
#[derive(Debug)]
pub struct ModelFailure {
    pub category: ErrorCategory,
    pub usage: Option<ModelUsage>,
}

impl From<ErrorCategory> for ModelFailure {
    fn from(category: ErrorCategory) -> Self {
        Self {
            category,
            usage: None,
        }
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

use std::{borrow::Cow, pin::Pin};

/// 可信宿主装配的 Provider 实现版本与非凭据配置摘要。
#[derive(Clone)]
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
