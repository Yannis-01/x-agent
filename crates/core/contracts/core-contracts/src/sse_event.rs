//! SSE 事件总线的共享契约：统一事件结构、追加输入、回放策略与持久化端口。
//!
//! 契约只描述"管道"的形状：`directory` 由 session 模块在源头填入 `payload`，
//! 回放策略由发布方在 append 时自带；本层与实现都不反查任何业务域。

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 流式增量事件类型：不进积压区、不写持久化、不可回放，只走 per-session 定向通道。
pub const STREAMING_EVENT_TYPES: [&str; 3] = [
    "message.part.delta",
    "message.part.updated",
    "session.next.compaction.delta",
];

/// 无 `session_id` 事件在积压区分桶时使用的占位键。
pub const NO_SESSION_BUCKET: &str = "__no_session__";

/// 判断事件类型是否属于流式增量。
pub fn is_streaming_event_type(event_type: &str) -> bool {
    STREAMING_EVENT_TYPES.contains(&event_type)
}

/// 回放策略：事件自带标记，SSE 管道只执行策略，不反查业务域。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum ReplayStrategy {
    /// 回放时无条件推送。
    #[default]
    Always,
    /// 回放时经 `ReplayGate` 校验挂起状态（防幽灵弹窗）。
    CheckPending,
    /// 传输层事件，永不回放。
    Never,
}

/// 事件发布失败，调用者不得将失败当作已交付。
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum EventAppendError {
    /// 所属总线代次已退役。
    #[error("event bus generation has retired")]
    Retired,
    /// 序号已耗尽，必须创建新的运行身份。
    #[error("event sequence exhausted")]
    SequenceExhausted,
    /// 有界工作队列已满。
    #[error("event bus worker queue is full")]
    Busy,
    /// 工作线程不可用。
    #[error("event bus worker is unavailable")]
    Unavailable,
    /// 来源已被业务事务撤销或删除，不得重新发布旧事实。
    #[error("event source was invalidated")]
    SourceInvalidated,
    #[error("event source must be committed in source sequence order")]
    SourceOutOfOrder,
    #[error("session_recovery_required")]
    RecoveryRequired,
    #[error("event source context is missing or invalid")]
    InvalidContext,
}

/// 发布结果中的持久化确认。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum EventPersistence {
    /// 已提交到持久回放窗口。
    Persisted,
    /// 只在当前运行可见；不得确认业务 outbox。
    LiveOnly,
}

/// 发布确认：事件身份与可依赖的持久化承诺。
#[derive(Clone, Debug)]
pub struct EventAppendReceipt {
    pub event: ServerEvent,
    pub persistence: EventPersistence,
}

/// 不含会话标识或业务正文的总线聚合观测。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SseEventBusObservation {
    pub active_streams: u64,
    pub queued_operations: usize,
    pub backlog_events: usize,
    pub streaming_channels: usize,
    pub persisted_confirmations: u64,
    pub live_only_confirmations: u64,
    pub replay_requests: u64,
    pub cache_replays: u64,
    pub storage_replays: u64,
    pub replay_truncations: u64,
    pub lagged_receivers: u64,
    pub persistence_degraded: bool,
}

/// SSE 事件总线的统一事件结构。
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ServerEvent {
    /// 业务事实稳定身份；用于至少一次投递去重。
    pub source_id: Option<String>,
    /// 业务事务 outbox 的提交顺序。
    pub source_sequence: Option<u64>,
    /// 事件唯一 ID，格式 `evt_{epoch}_{sequence}`。
    pub id: String,
    /// 进程内全局单调递增序号；持久化开启时进程重启后从存储续接。
    pub sequence: u64,
    /// 事件类型字符串。
    pub event_type: String,
    /// 关联会话 ID。
    pub session_id: Option<String>,
    /// 父会话 ID（task.* 多路路由）。
    pub parent_session_id: Option<String>,
    /// 事件数据。`directory` 字段由 session 模块源头填入，SSE 层只读。
    pub payload: Value,
    /// ISO-8601 时间戳。
    pub created_at: String,
    /// 回放策略。只参与回放决策，不进入传输层负载。
    #[serde(skip)]
    pub replay_strategy: ReplayStrategy,
}

impl ServerEvent {
    /// 读取事件自带的 `directory`（只读 payload，不反查）。
    pub fn directory(&self) -> Option<&str> {
        self.payload.get("directory").and_then(Value::as_str)
    }
}

/// 事件追加输入。`directory` 等业务上下文一律放进 `payload`，由源头填写。
#[derive(Clone, Debug)]
pub struct EventAppendInput {
    pub source_id: Option<String>,
    pub source_sequence: Option<u64>,
    pub event_type: String,
    pub session_id: Option<String>,
    pub parent_session_id: Option<String>,
    pub payload: Value,
    pub replay_strategy: ReplayStrategy,
}

impl EventAppendInput {
    /// 创建追加输入。无会话事件传 `None`。
    pub fn new(event_type: impl Into<String>, session_id: Option<String>, payload: Value) -> Self {
        Self {
            source_id: None,
            source_sequence: None,
            event_type: event_type.into(),
            session_id,
            parent_session_id: None,
            payload,
            replay_strategy: ReplayStrategy::Always,
        }
    }

    /// 标记回放策略（如 `permission.asked` 标记 `CheckPending`）。
    pub fn with_replay_strategy(mut self, strategy: ReplayStrategy) -> Self {
        self.replay_strategy = strategy;
        self
    }

    /// 补充父会话 ID（task.* 多路路由）。
    pub fn with_parent_session_id(mut self, parent: Option<String>) -> Self {
        self.parent_session_id = parent;
        self
    }

    /// 绑定同一业务事务生成的稳定事实身份与顺序。
    pub fn with_source(mut self, source_id: String, source_sequence: u64) -> Self {
        self.source_id = Some(source_id);
        self.source_sequence = Some(source_sequence);
        self
    }
}

/// 回放结果：事件列表 + 游标是否已不可确认（真截断）。
#[derive(Clone, Debug, Default)]
pub struct ReplayOutcome {
    /// 游标之后按序号升序排列的事件。
    pub events: Vec<ServerEvent>,
    /// 游标位置无法确认（积压区与持久化窗口都找不到该游标）。
    pub truncated: bool,
}

/// 短期投递回放端口；业务状态真相源由各业务域维护，内存实现只提供进程内回放。
///
/// 实现方负责自身的容量治理（TTL、条数、字节阈值与降级），
/// 总线使用 `append_confirmed` 区分持久确认与当前运行可见，写入失败必须暴露降级。
pub trait EventService: Send + Sync {
    /// 由有界工作线程周期调用，维护短期投递窗口。
    fn maintain(&self) {}
    /// 已持久化事实的原始确认，供重试去重；不可用时不得伪造确认。
    fn find_source(&self, _source_id: &str) -> Result<Option<ServerEvent>, EventAppendError> {
        Ok(None)
    }
    /// 追加一条非流式事件。流式增量事件由调用方拦截，不会进入此端口。
    fn append(&self, event: &ServerEvent);

    /// 追加并确认落盘；未实现确认的后端只承诺当前运行可见。
    fn append_confirmed(&self, event: &ServerEvent) -> Result<EventPersistence, EventAppendError> {
        self.append(event);
        Ok(EventPersistence::LiveOnly)
    }

    /// 是否是持久化后端；显式注入的内存测试后端不触发运行故障通知。
    fn persistent(&self) -> bool {
        true
    }

    /// 存储健康与单条事件落盘确认分开报告。
    fn degraded(&self) -> bool {
        false
    }

    /// 回放 `after` 之后的全局事件；`None` 表示从最早持久化事件开始。
    fn replay_all(&self, after: Option<u64>) -> ReplayOutcome;

    /// 回放 `after` 之后指定会话的事件。
    fn replay_session(&self, session_id: &str, after: Option<u64>) -> ReplayOutcome;

    /// 启动时恢复可用性（完整性检查失败时重建空的持久化窗口）。
    fn ensure_ready(&self);

    /// 持久化窗口内的最大序号，供进程重启后续接全局序号。
    fn max_sequence(&self) -> u64;
}

/// 回放策略校验端口（防幽灵弹窗）。
///
/// 由权限、问题等业务域各自注册实现；域内部查自己的挂起状态，
/// SSE 管道只认这一通用接口，不反查任何域。
pub trait ReplayGate: Send + Sync {
    /// 事件对应的挂起状态是否仍然存在；`false` 表示回放时应跳过。
    fn should_replay(&self, event: &ServerEvent) -> bool;
}

/// 业务域持有的注册租约；释放后撤销未来回调，已开始的回调可以完成。
pub struct EventRegistration(Option<Box<dyn FnOnce() + Send + Sync>>);

impl EventRegistration {
    pub fn new(cleanup: impl FnOnce() + Send + Sync + 'static) -> Self {
        Self(Some(Box::new(cleanup)))
    }
}

impl Drop for EventRegistration {
    fn drop(&mut self) {
        if let Some(cleanup) = self.0.take() {
            cleanup();
        }
    }
}

impl std::fmt::Debug for EventRegistration {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EventRegistration")
            .finish_non_exhaustive()
    }
}

/// 回放截断原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TruncationReason {
    /// 积压区与持久化窗口都无法确认游标（同进程淘汰或窗口过期）。
    BacklogTruncated,
    /// 服务重启后内存清空且持久化窗口也无法确认游标。
    ServerRestarted,
    /// 实时通道消费过慢（broadcast Lagged），丢失一批实时事件。
    LaggingReceiver,
    /// 存储降级，必须等待恢复后重新获取权威状态。
    PersistenceDegraded,
}

impl TruncationReason {
    /// 传输层 `server.replay_truncated` 事件的 reason 取值。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BacklogTruncated => "backlog_truncated",
            Self::ServerRestarted => "server_restarted",
            Self::LaggingReceiver => "lagging_receiver",
            Self::PersistenceDegraded => "persistence_degraded",
        }
    }
}

/// 回放截断通知：游标已不可恢复，客户端应丢弃游标并触发 REST 刷新。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReplayTruncated {
    pub reason: TruncationReason,
    /// 客户端携带的失效游标。
    pub last_event_id: String,
    /// 服务端当前最新事件 ID。
    pub current_event_id: String,
}

/// 校验复合游标并读取序号；旧格式和非规范表示返回 None。
pub fn parse_event_id(value: &str) -> Option<u64> {
    parse_event_cursor(value).map(|(_, sequence)| sequence)
}

/// 解析运行身份与序号；身份是 32 位小写十六进制，序号不超过 SQLite 上限。
pub fn parse_event_cursor(value: &str) -> Option<(&str, u64)> {
    let (epoch, number) = value.strip_prefix("evt_")?.split_once('_')?;
    if epoch.len() != 32
        || !epoch
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return None;
    }
    let sequence = number.parse::<u64>().ok()?;
    (sequence <= i64::MAX as u64 && number == sequence.to_string()).then_some((epoch, sequence))
}

/// 一次权威状态读取的业务提交水位。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EventStateSnapshot {
    /// 屏障完成前阻止删除确认映射；不进入传输负载。
    #[serde(skip)]
    pub retention: Option<std::sync::Arc<EventRegistration>>,
    pub source_sequence: u64,
    pub state: Value,
}

/// 可靠业务发布与恢复端口；实现方拥有业务事务及访问控制。
pub trait SseEventSource: Send + Sync + 'static {
    /// 校验显式订阅范围；目录与会话必须属于读取主体。
    fn allows_scope(
        &self,
        owner: &str,
        directory: Option<&str>,
        session: Option<&str>,
    ) -> Result<bool, String>;
    /// 绑定实时输出前读取已授权会话的目录上下文。
    fn directory(&self, owner: &str, session: &str) -> Result<Option<String>, String>;
    /// 最早未确认事件优先；返回有界批次。
    fn pending(&self, limit: usize) -> Result<Vec<EventAppendInput>, String>;
    /// 同一业务快照中读取状态与 outbox 高水，校验会话和目录归属。
    fn snapshot(
        &self,
        owner: &str,
        directory: Option<&str>,
        session: Option<&str>,
    ) -> Result<EventStateSnapshot, String>;
    /// H 及之前全部确认后返回当前运行对应游标；未完成返回 None。
    fn barrier(&self, through: u64, epoch: &str) -> Result<Option<String>, String>;
    /// 业务域确认历史交互是否仍待处理。
    fn should_replay(&self, event: &ServerEvent) -> bool;
}
