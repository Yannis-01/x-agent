//! Bounded business configuration, clock and random ID sources.
use crate::contracts::permission_approval::*;
use std::{
    fmt::Write,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// All in-memory request, observation and effect bounds.
#[derive(Clone, Debug)]
pub struct ApprovalLimits {
    /// Global Pending cap.
    pub pending_limit: usize,
    /// Pending cap per exact scope.
    pub per_scope_limit: usize,
    /// Total retained records.
    pub record_limit: usize,
    /// Global result observers.
    pub waiter_limit: usize,
    /// Observers on one request.
    pub per_request_waiter_limit: usize,
    /// Maximum pending-page size.
    pub page_limit: usize,
    /// Maximum bounded request and feedback data bytes.
    pub payload_limit: usize,
    /// Accepted unfinished effects.
    pub effect_limit: usize,
    /// Effects allowed to be claimed concurrently.
    pub effect_concurrency: usize,
    /// 默认等待时限。None 表示未配置时永不超时。
    /// 这里单独设置的值优先；没有设置时读取配置里的 permissionWaitTimeoutMs（正数生效，未配置、0 或负数表示永不超时）。
    pub default_timeout: Option<Duration>,
    /// Maximum explicit user-decision timeout.
    pub max_timeout: Duration,
    /// Processing budget including time before effect starts.
    pub effect_timeout: Duration,
    /// Retention after decision and effect both finish.
    pub retention: Duration,
}
impl Default for ApprovalLimits {
    fn default() -> Self {
        Self {
            pending_limit: 1024,
            per_scope_limit: 128,
            record_limit: 8192,
            waiter_limit: 4096,
            per_request_waiter_limit: 64,
            page_limit: 100,
            payload_limit: 65536,
            effect_limit: 256,
            effect_concurrency: 16,
            default_timeout: None,
            max_timeout: Duration::from_secs(86400),
            effect_timeout: Duration::from_secs(30),
            retention: Duration::from_secs(300),
        }
    }
}
/// 配置里的默认审批超时。审批插件在配置变更时更新它；未配置或表示永不超时时为 None。
pub type SettingsTimeout = Arc<std::sync::RwLock<Option<Duration>>>;

/// 创建一个尚未从配置读取过超时的共享值。
pub fn settings_timeout() -> SettingsTimeout {
    Arc::new(std::sync::RwLock::new(None))
}

/// 读取配置里的默认超时；锁不可用时按未配置处理。
pub(crate) fn configured_timeout(cell: &SettingsTimeout) -> Option<Duration> {
    cell.read().ok().and_then(|value| *value)
}

/// Convert durations without truncation or silent wraparound.
pub(crate) fn millis(duration: Duration) -> Result<u64, ApprovalError> {
    if duration.is_zero() {
        return Err(ApprovalError::InvalidRequest(
            "duration must be positive".into(),
        ));
    }
    let rounded = duration
        .as_nanos()
        .checked_add(999_999)
        .ok_or_else(|| ApprovalError::InvalidRequest("duration overflow".into()))?
        / 1_000_000;
    let value = u64::try_from(rounded)
        .map_err(|_| ApprovalError::InvalidRequest("duration overflow".into()))?;
    Ok(value)
}
impl ApprovalLimits {
    /// Validate every configured boundary before accepting requests.
    pub fn validate(&self) -> Result<(), ApprovalError> {
        if [
            self.pending_limit,
            self.per_scope_limit,
            self.record_limit,
            self.waiter_limit,
            self.per_request_waiter_limit,
            self.page_limit,
            self.payload_limit,
            self.effect_limit,
            self.effect_concurrency,
        ]
        .contains(&0)
            || self.effect_concurrency > self.effect_limit
        {
            return Err(ApprovalError::InvalidRequest(
                "invalid capacity configuration".into(),
            ));
        }
        for duration in [self.max_timeout, self.effect_timeout, self.retention] {
            millis(duration)?;
        }
        if let Some(default) = self.default_timeout {
            millis(default)?;
        }
        if self
            .default_timeout
            .is_some_and(|default| default > self.max_timeout)
        {
            return Err(ApprovalError::InvalidRequest(
                "default timeout exceeds maximum".into(),
            ));
        }
        Ok(())
    }
}

/// Freshly authenticated caller, supplied by the host for each approval operation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum KernelApprovalPrincipal {
    /// A trusted local operator with access to the host's conversations.
    LocalOperator,
    /// A user restricted to approvals bound to this exact subject.
    User(String),
}

/// Host bridge to the durable kernel approval domain. None means an unknown ID.
pub trait KernelApprovalBridge: Send + Sync {
    /// Durable pending approvals for the public SDK list.
    fn pending(
        &self,
        principal: KernelApprovalPrincipal,
    ) -> futures_util::future::BoxFuture<'_, Result<Vec<PendingPermission>, ApprovalError>>;
    /// Answers an existing kernel approval and wakes its owning run.
    fn reply(
        &self,
        principal: KernelApprovalPrincipal,
        request: ReplyPermission,
    ) -> futures_util::future::BoxFuture<'_, Result<Option<bool>, ApprovalError>>;
}

/// Dependency injection for the independent plugin.
#[derive(Clone)]
pub struct ApprovalConfig {
    /// A private headless process cannot collect an interactive decision.
    pub interactive: bool,
    /// Optional host-owned kernel approval routing.
    pub kernel_bridge: Option<Arc<dyn KernelApprovalBridge>>,
    /// Business bounds.
    pub limits: ApprovalLimits,
    /// Business clock.
    pub clock: Arc<dyn ApprovalClock>,
    /// Random request identifiers.
    pub ids: Arc<dyn AskIdSource>,
    /// Optional replacement backend; absent selects a fresh memory store.
    pub store_factory: Option<Arc<dyn ApprovalStoreFactory>>,
    /// Optional external projection adapter.
    pub events: Option<Arc<dyn ApprovalEventSink>>,
    /// Cordis-owned maintenance frequency.
    pub tick_interval: Duration,
    /// 是否由本插件注册“始终允许”的三种授权处理器。
    pub register_builtin_effects: bool,
    /// 读取审批等待超时的配置入口；默认超时未单独设置时，使用配置里的 permissionWaitTimeoutMs。
    pub settings_reader: Option<
        Arc<dyn codeagent_plugin_permission::permission_evaluate::config::ReadPermissionSettings>,
    >,
}
impl Default for ApprovalConfig {
    fn default() -> Self {
        Self {
            interactive: true,
            kernel_bridge: None,
            limits: ApprovalLimits::default(),
            clock: Arc::new(SystemClock::default()),
            ids: Arc::new(RandomAskIds),
            store_factory: None,
            events: None,
            tick_interval: Duration::from_millis(100),
            register_builtin_effects: true,
            settings_reader: None,
        }
    }
}

/// Production clock separates monotonic comparisons from wall-clock display.
pub struct SystemClock {
    origin: Instant,
}
impl Default for SystemClock {
    fn default() -> Self {
        Self {
            origin: Instant::now(),
        }
    }
}
impl ApprovalClock for SystemClock {
    fn monotonic_ms(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
    fn wall_ms(&self) -> u64 {
        u64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
        )
        .unwrap_or(u64::MAX)
    }
}
/// Secure system randomness; failure never falls back to a local counter.
pub struct RandomAskIds;
impl AskIdSource for RandomAskIds {
    fn next_id(&self) -> Result<String, ApprovalError> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|_| ApprovalError::RandomnessUnavailable)?;
        let mut id = String::new();
        id.try_reserve(64)
            .map_err(|_| ApprovalError::CapacityExceeded)?;
        // 请求 ID 的约定格式：perm-<毫秒时间戳>-<随机数>。
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|passed| u64::try_from(passed.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0);
        write!(&mut id, "perm-{millis}-").map_err(|_| ApprovalError::CapacityExceeded)?;
        for byte in bytes {
            write!(&mut id, "{byte:02x}").map_err(|_| ApprovalError::CapacityExceeded)?;
        }
        Ok(id)
    }
}
