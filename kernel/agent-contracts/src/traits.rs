//! 插件、能力和存储边界 Trait。

use super::{
    CallContext, CreateSession, Cursor, EventBatch, PluginId, PluginVersion, SessionId, SnapshotId,
    SubmitTurn,
};
use std::fmt;

pub struct PluginDescriptor {
    pub plugin_id: PluginId,
    pub plugin_version: PluginVersion,
}
// 以下空类型为详细协议模型预留稳定名称，具体线上的数据结构由适配器提供。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InjectSpec;
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Context;
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GenerationHandle;
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ModelRequest;
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ModelResult;
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ModelStream;
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ToolDescriptor;
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ToolInput;
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ToolContext;
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ToolResult;
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PolicyInput;
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PolicyDecision;
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Message;
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SessionRecord;
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SessionSnapshot;
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TurnRecord;
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TurnTransition;
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RecoverableTurn;
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DurableEvent;
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EventPosition;

pub type Version = i64;
pub type StoreResult<T> = Result<T, StoreError>;
/// 存储错误与 SQLite 或 ORM 类型解耦。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoreError {
    pub message: String,
}
impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.message.fmt(f)
    }
}
impl std::error::Error for StoreError {}

/// 进程内静态插件生命周期契约。动态插件通过带版本的协议边界通信，
/// 不把 Rust Trait 对象作为 ABI 跨库传递。
pub trait Plugin: Send + Sync + 'static {
    type Config: Send + Sync;
    type Prepared: Send + Sync;
    type Error: std::error::Error + Send + Sync + 'static;
    fn descriptor(&self) -> PluginDescriptor;
    fn dependencies(&self) -> InjectSpec;
    fn prepare(&self, config: Self::Config) -> Result<Self::Prepared, Self::Error>;
    async fn apply(
        &self,
        ctx: Context,
        prepared: Self::Prepared,
    ) -> Result<GenerationHandle, Self::Error>;
}

/// 模型 Provider 边界，流式输出与持久事件保持分离。
pub trait ModelProvider: Send + Sync {
    async fn complete(
        &self,
        request: ModelRequest,
        ctx: CallContext,
    ) -> Result<ModelResult, StoreError>;
    async fn stream(
        &self,
        request: ModelRequest,
        ctx: CallContext,
    ) -> Result<ModelStream, StoreError>;
}

/// 由应用能力网关暴露的工具能力。
pub trait Tool: Send + Sync {
    fn descriptor(&self) -> ToolDescriptor;
    async fn invoke(&self, input: ToolInput, ctx: ToolContext) -> Result<ToolResult, StoreError>;
}

/// 特权操作执行前调用的 Policy 决策点。
pub trait Policy: Send + Sync {
    async fn decide(&self, input: PolicyInput) -> Result<PolicyDecision, StoreError>;
}

/// 持久 Session 契约草案。当前会话创建使用 [`crate::SessionCreator`] 的原子命令。
pub trait SessionStore: Send + Sync {
    async fn create(&self, input: CreateSession) -> StoreResult<SessionRecord>;
    async fn append_message(&self, session_id: SessionId, message: Message)
    -> StoreResult<Version>;
    async fn get_snapshot(&self, session_id: SessionId) -> StoreResult<SessionSnapshot>;
}

/// Turn 存储契约草案。接纳和迁移需要按生产事务补齐能力绑定、审批和调用账本。
pub trait TaskStateStore: Send + Sync {
    async fn admit_turn(&self, input: SubmitTurn) -> StoreResult<TurnRecord>;
    async fn commit_transition(&self, transition: TurnTransition) -> StoreResult<Version>;
    async fn list_recoverable(&self) -> StoreResult<Vec<RecoverableTurn>>;
}

/// 持久事件契约草案。当前读取使用 [`crate::VerifiedEventReader`]，业务事务负责事实写入。
pub trait EventStore: Send + Sync {
    async fn append(&self, event: DurableEvent) -> StoreResult<EventPosition>;
    async fn read_from(&self, cursor: Cursor) -> StoreResult<EventBatch>;
    async fn save_snapshot(&self, snapshot: SessionSnapshot) -> StoreResult<SnapshotId>;
}
