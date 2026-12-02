//! 会话准备和三个执行阶段的服务边界，适配器由装配方提供。
use super::{AgentContext, RunId, TurnData, UsageSummary};
use crate::SessionId;
use serde::{Deserialize, Serialize};

/// 会话准备错误。并发创建返回 AlreadyExists 时，Runtime 可转入一次恢复。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum SessionDelegateError {
    NotFound,
    AlreadyExists,
    Unavailable,
    Failed(String),
}
impl std::fmt::Display for SessionDelegateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for SessionDelegateError {}

/// 按会话标识查询存在性和是否已加载。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SessionQueryInput {
    pub session_id: SessionId,
}
/// 会话服务返回的存在性与驻留状态，Runtime 校验返回的会话标识。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SessionData {
    pub session_id: SessionId,
    /// 记录仍存在时为真；Runtime 会校验返回标识是否与查询一致。
    pub exists: bool,
    /// 为真时该会话已就绪，可跳过恢复步骤。
    #[serde(default)]
    pub in_memory: bool,
}
/// 指定需从持久状态恢复的会话。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SessionResumeInput {
    pub session_id: SessionId,
}
/// 指定首次使用时需要建立的会话。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SessionCreateInput {
    pub session_id: SessionId,
}

/// 在提交进入队列之前检查或准备会话。
pub trait SessionDelegate: Send + Sync {
    /// 查询会话的存在性，返回 None 表示当前未找到。
    fn query_session(
        &self,
        input: SessionQueryInput,
    ) -> impl std::future::Future<Output = Result<Option<SessionData>, SessionDelegateError>> + Send;
    /// 加载已有会话，使后续请求可直接复用。
    fn resume_session(
        &self,
        input: SessionResumeInput,
    ) -> impl std::future::Future<Output = Result<SessionData, SessionDelegateError>> + Send;
    /// 创建新会话，并向并发创建方报告标识冲突。
    fn create_session(
        &self,
        input: SessionCreateInput,
    ) -> impl std::future::Future<Output = Result<SessionData, SessionDelegateError>> + Send;
}

/// 装配模型输入所需的用户消息、实例配置与本 Run 已完成轮次。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ContextAssemblyInput {
    pub run_id: RunId,
    /// 此前已结算的 Turn，按执行顺序排列。
    #[serde(default)]
    pub history: Vec<TurnData>,
    pub prompt: super::Prompt,
    pub context: AgentContext,
}
/// 交给模型阶段的消息序列和装配消耗。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ContextAssemblyOutput {
    /// 下一阶段按此顺序向模型提供消息。
    pub messages: Vec<crate::KernelMessage>,
    pub usage: UsageSummary,
}
/// 区分协作取消和上下文装配失败。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ContextAssemblyError {
    Cancelled,
    Failed(String),
}

/// 上下文装配后的有序消息和本次调用使用的模型配置。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ModelRequestInput {
    pub run_id: RunId,
    /// 保留消息角色和顺序，供提供方映射到自己的请求格式。
    pub messages: Vec<crate::KernelMessage>,
    pub context: AgentContext,
}
/// 返回模型回复、解析出的工具调用和提供方确认的使用量。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ModelRequestOutput {
    /// 适配器实际发送请求后置位；空实现可返回未提交。
    #[serde(default)]
    pub submitted: bool,
    /// 提供方无法给出完整用量时置位，以便引擎阻止未知预算下的后续请求。
    #[serde(default)]
    pub usage_unknown: bool,
    pub response: String,
    /// 模型返回的调用顺序作为工具批次和结果的索引。
    pub tool_calls: Vec<String>,
    pub usage: UsageSummary,
}
/// 模型适配器的失败分类，供引擎判定是否允许续推处理。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ModelRequestError {
    Cancelled,
    ContextLimitExceeded(String),
    Transient(String),
    InvalidRequest(String),
    Failed(String),
}

/// 待提交给工具适配器的一批调用，各位置对应模型输出的原始顺序。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ToolExecutionInput {
    pub run_id: RunId,
    pub tool_calls: Vec<String>,
}
/// 每个输入槽位须有一个同位置的结果，包含失败、跳过等终态。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ToolExecutionOutput {
    /// 结果数必须与提交的调用数相等。
    pub results: Vec<ToolResult>,
    pub usage: UsageSummary,
}
/// 工具适配器的批次级错误，单个调用的结果放入 ToolResult。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ToolExecutionError {
    Cancelled,
    Failed(String),
}

/// 负责从当前输入及历史构造模型消息。
pub trait ContextAssemblyDelegate: Send + Sync {
    /// 装配期间监听当前 Run 的取消信号。
    fn execute_context_assembly(
        &self,
        input: ContextAssemblyInput,
        cancellation: crate::CancellationToken,
    ) -> impl std::future::Future<Output = Result<ContextAssemblyOutput, ContextAssemblyError>> + Send;
}
/// 向选定模型提交消息，并区分提交前与提交后的失败。
pub trait ModelRequestDelegate: Send + Sync {
    /// 执行一次模型交互，返回可交付文本、工具请求及用量。
    fn execute_model_request(
        &self,
        input: ModelRequestInput,
        cancellation: crate::CancellationToken,
    ) -> impl std::future::Future<Output = Result<ModelRequestOutput, ModelRequestFailure>> + Send;
}
/// 处理有序工具批次，对外保留输入与结果的槽位对应关系。
pub trait ToolExecutionDelegate: Send + Sync {
    /// 执行或跳过各项调用，取消时结束正在等待的操作。
    fn execute_tool_execution(
        &self,
        input: ToolExecutionInput,
        cancellation: crate::CancellationToken,
    ) -> impl std::future::Future<Output = Result<ToolExecutionOutput, ToolExecutionError>> + Send;
}

/// 失败时仍携带是否已提交及已知用量，供 Finalize 结算。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ModelRequestFailure {
    pub error: ModelRequestError,
    /// 用于区分提供方收取请求后的失败与本地提交前校验失败。
    pub submitted: bool,
    /// 已提交且用量未知时为 None，避免按零用量继续推理。
    pub usage: Option<UsageSummary>,
}
impl ModelRequestFailure {
    /// 标记请求尚未提交的失败，不计入逻辑模型请求次数。
    pub fn before_submit(error: ModelRequestError) -> Self {
        Self {
            error,
            submitted: false,
            usage: None,
        }
    }
}
/// 对应一个工具调用的结果；OutcomeUnknown 表示无法确认副作用是否发生。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ToolResult {
    Completed(String),
    Failed(String),
    Rejected(String),
    Cancelled,
    Skipped,
    OutcomeUnknown,
}
