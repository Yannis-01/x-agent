//! 以原子业务操作提供 Turn 持久化，可信调用方持有已经协调的状态迁移。

use crate::{PublicModelError, TurnState};
use std::{error::Error, fmt};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DurableTurnVersion {
    pub state: TurnState,
    pub version: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DurableTurnTransition<'a> {
    pub turn_id: &'a str,
    pub session_id: &'a str,
    pub before: DurableTurnVersion,
    pub after: DurableTurnVersion,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TurnControlKind<'a> {
    Cancel { reason: &'a str },
    Resume,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TurnControlCommand<'a> {
    pub turn_id: &'a str,
    pub request_id: &'a str,
    pub idempotency_key: &'a str,
    pub expected_version: i64,
    pub kind: TurnControlKind<'a>,
}

#[derive(Debug, Eq, PartialEq)]
pub struct TurnControlReceipt {
    pub turn_id: String,
    pub session_id: String,
    pub state: TurnState,
    pub state_version: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TurnLifecycleErrorKind {
    IdempotencyConflict,
    StateConflict,
    SessionRecoveryRequired,
    WriteContention,
    Unavailable,
}

#[derive(Debug)]
pub struct TurnLifecycleError {
    kind: TurnLifecycleErrorKind,
    source: Option<Box<dyn Error + Send + Sync>>,
}

impl TurnLifecycleError {
    pub fn new(kind: TurnLifecycleErrorKind) -> Self {
        Self { kind, source: None }
    }

    pub fn with_source(
        kind: TurnLifecycleErrorKind,
        source: impl Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            kind,
            source: Some(Box::new(source)),
        }
    }

    pub fn kind(&self) -> TurnLifecycleErrorKind {
        self.kind
    }

    pub fn into_source(self) -> Option<Box<dyn Error + Send + Sync>> {
        self.source
    }
}

impl fmt::Display for TurnLifecycleError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self.kind {
            TurnLifecycleErrorKind::IdempotencyConflict => "Turn idempotency key conflicts",
            TurnLifecycleErrorKind::StateConflict => "Turn or execution slot changed",
            TurnLifecycleErrorKind::SessionRecoveryRequired => "Session requires recovery",
            TurnLifecycleErrorKind::WriteContention => "Turn write is temporarily busy",
            TurnLifecycleErrorKind::Unavailable => "Turn lifecycle persistence is unavailable",
        })
    }
}

impl Error for TurnLifecycleError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.source.as_deref().map(|source| source as &dyn Error)
    }
}

/// 同步可信存储端口。各项提交同时更新排队状态和领域事实，事务失败时全部回滚。
pub trait TurnLifecycleStore: Send + Sync {
    /// 查询确切运行版本是否占用待确认的外部调用槽。对账提交必须重新核实。
    fn pending_external_invocation(
        &self,
        turn_id: &str,
        version: i64,
    ) -> Result<bool, TurnLifecycleError>;

    /// 按完整命令检查已提交回执。幂等键相同而命令不同应返回冲突。
    fn find_control(
        &self,
        command: TurnControlCommand<'_>,
    ) -> Result<Option<TurnControlReceipt>, TurnLifecycleError>;

    /// 控制结果、事实、后继执行槽和幂等回执在同一事务提交。
    fn commit_control(
        &self,
        command: TurnControlCommand<'_>,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
    ) -> Result<(), TurnLifecycleError>;

    /// 冻结当前运行版本的输出与最终状态，一并提交领域事实和后继执行槽。
    fn commit_completion(
        &self,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
        output_json: Option<&str>,
    ) -> Result<(), TurnLifecycleError>;

    /// 提交受支持的运行阶段、失败或对账状态。对账要求关联尚未确认的调用意图。
    fn commit_runtime_transition(
        &self,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
    ) -> Result<(), TurnLifecycleError>;

    /// Commit a failed Turn and its public model error as a single durable fact.
    fn commit_model_failure(
        &self,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
        _error: PublicModelError,
    ) -> Result<(), TurnLifecycleError> {
        if transition.after.state != TurnState::Failed {
            return Err(TurnLifecycleError::new(
                TurnLifecycleErrorKind::StateConflict,
            ));
        }
        self.commit_runtime_transition(transition, promotion)
    }
}
